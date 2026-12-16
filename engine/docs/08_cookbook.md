# 08. Книга рецептов (Cookbook)

Готовые модульные паттерны для быстрого построения игр на `approximate`.

---

## Рецепт 1. Собственный игровой плагин с Rollback-компонентом

```rust
use approximate::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Lifetime {
    pub remaining: f32,
}

pub const TYPE_LIFETIME: NetTypeId = NetTypeId(250);

pub struct LifetimePlugin;

impl Plugin for LifetimePlugin {
    fn name(&self) -> &'static str {
        "LifetimePlugin"
    }

    fn build(&self, world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
        world.registry.register_component::<Lifetime>(TYPE_LIFETIME);

        schedule.add_fn(
            Stage::Gameplay,
            "lifetime::tick",
            Access::new().write_component::<Lifetime>(),
            |ctx| {
                let dt = ctx.fixed_dt();
                for (entity, life) in ctx.query::<&mut Lifetime>().iter() {
                    life.remaining -= dt;
                    if life.remaining <= 0.0 {
                        // Безопасное детерминированное удаление после волны:
                        ctx.commands.despawn(entity);
                    }
                }
            },
        );
    }
}
```

---

## Рецепт 2. Плавный контроллер персонажа с проверкой земли через `shapecast_sphere`

```rust
use approximate::prelude::*;

pub fn move_character(
    world: &mut ApproxWorld,
    player_entity: Entity,
    input: &PlayerInput,
) {
    let dt = world.timestep.fixed_dt;
    let pos = match world.ecs.get::<&Transform>(player_entity) {
        Ok(tf) => tf.position,
        Err(_) => return,
    };

    // 1. Проверяем землю сферическим shapecast, исключая самого игрока и сенсоры
    let grounded = world
        .resources
        .get::<PhysicsWorld>()
        .and_then(|phys| {
            phys.shapecast_sphere(
                pos,
                0.35,
                Vec3::NEG_Y,
                0.65,
                SpatialQueryFilter {
                    exclude_entity: Some(player_entity),
                    exclude_sensors: true,
                    ..Default::default()
                },
            )
        })
        .is_some();

    // 2. Экспоненциально сглаженный разгон/торможение (как в otterbox)
    if let Ok(mut vel) = world.ecs.get::<&mut Velocity>(player_entity) {
        let mut wish = Vec3::new(input.move_axis[0], 0.0, input.move_axis[1]);
        if wish.length_squared() > 1.0 {
            wish = wish.normalize();
        }
        let target_v = wish * 8.5;
        let accel = if wish.length_squared() > 1e-4 { 14.0 } else { 11.0 };
        let blend = 1.0 - (-accel * dt).exp();
        vel.linear.x += (target_v.x - vel.linear.x) * blend;
        vel.linear.z += (target_v.z - vel.linear.z) * blend;

        if grounded && input.is_pressed(approximate::core::BTN_JUMP) && vel.linear.y <= 0.1 {
            vel.linear.y = 7.8;
        }
    }
}
```

---

## Рецепт 3. Спавн `.glb` модели с физическим коллайдером

```rust
fn spawn_glb_prop(ctx: &mut SetupContext<'_>, path: &str, pos: Vec3) -> Result<Entity, String> {
    let mesh = load_gltf_merged(path, Some(1.6))?;
    let mesh_h = ctx.renderer.assets.upload_mesh(ctx.device, &mesh);
    let mat_white = ctx.renderer.assets.add_material(MaterialData::color(1.0, 1.0, 1.0));

    let e = ctx.world.ecs.spawn((
        Transform::from_position(pos),
        RigidBody::dynamic(),
        Collider::cuboid(0.8, 0.4, 0.4).with_friction(0.65),
        Velocity::ZERO,
        ExternalForce::default(),
        MeshHandle(mesh_h),
        MaterialHandle(mat_white),
    ));
    Ok(e)
}
```

---

## Рецепт 4. Иерархия `Parent` (например, оружие или башня на технике)

```rust
let tank = world.ecs.spawn((
    Transform::from_xyz(0.0, 0.5, 0.0),
    RigidBody::dynamic(),
    Collider::cuboid(1.2, 0.5, 1.8),
    Velocity::ZERO,
    MeshHandle(hull_mesh),
    MaterialHandle(hull_mat),
));

// Башня привязана к корпусу через `Parent(tank)`.
// `PropagateTransformsSystem` автоматически вычисляет `GlobalTransform`,
// а `SavePrevTransformsSystem` сохраняет `PrevGlobalTransform` для плавной интерполяции!
let _turret = world.ecs.spawn((
    Transform::from_xyz(0.0, 0.65, 0.0),
    Parent(tank),
    MeshHandle(turret_mesh),
    MaterialHandle(turret_mat),
));
```

---

## Рецепт 5. Автоматический headless-тест детерминизма вашей игры

Рекомендуется писать такой тест для каждого игрового плагина — он выполняется за миллисекунды без GPU и гарантирует, что сетевой откат никогда не сломается:

```rust
#[test]
fn my_game_is_deterministic_across_rollback() {
    let mut sim = Simulation::builder(WorldId(1))
        .with_seed(42)
        .with_snapshot_capacity(256)
        .add_plugin(PhysicsPlugin::default())
        .add_plugin(MyGamePlugin)
        .build();

    spawn_test_level(&mut sim.world);

    sim.step_n(120, false);
    sim.world.record_snapshot().unwrap();
    let snap_tick = sim.world.tick;

    sim.step_n(180, false);
    let expected_hash = sim.world.state_hash();

    sim.world.rollback_to(snap_tick).unwrap();
    sim.step_n(180, false);

    assert_eq!(sim.world.state_hash(), expected_hash);
}
```
