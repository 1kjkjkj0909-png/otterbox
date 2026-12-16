# 01. Быстрый старт, создание новой игры и сборка `.exe`

## 1. Требования к окружению

- **Rust toolchain:** стабильный `rustc` / `cargo` (проверено на `rustc 1.99.1`, `edition = "2021"`).
- **GPU:** любой адаптер с поддержкой Vulkan, DirectX 12 или Metal (для headless-серверов и тестов ядра/физики/сети GPU не требуется).
- **Быстрый линкер (уже настроен):** в [`.cargo/config.toml`](../.cargo/config.toml) для `x86_64-pc-windows-msvc` подключён встроенный `rust-lld.exe` и удобные алиасы.

### Алиасы Cargo (`.cargo/config.toml`)

| Команда | Что делает |
|---|---|
| `cargo otterbox` | Запускает игру `otterbox` из соседней папки `../otterbox` с `--features approximate/dynamic_linking` (пересборка ~1–2 сек; выполнять из папки `engine/`) |
| `cargo dev-run --example 03_texel_splatting` | Запускает пример с динамической линковкой |
| `cargo dev-build` | Быстрая сборка с динамической линковкой |
| `cargo dev-check` | Проверка типов и компиляции |
| `cargo test --workspace` | Запуск всех юнит- и GPU-тестов |
| `cargo clippy --workspace --all-targets -- -D warnings` | Строгий статический анализ без предупреждений |

---

## 2. Как работает быстрая пересборка (Dynamic Linking)

При разработке игр основное время линковки обычно уходит на `wgpu`, `rapier3d` и `egui`.
В `approximate` всё ядро собрано в опциональный крейт [`crates/approx_dylib`](../crates/approx_dylib).

- **Во время разработки:** включайте фичу `approximate/dynamic_linking`. Cargo один раз компилирует `approx_dylib.dll`, а при правке кода вашей игры перелинковывается только тонкий `.exe` игры за ~1–2 секунды.
- **При релизе для друзей / игроков:** **НЕ** включайте `dynamic_linking`. Статическая сборка `--release` соберёт единый автономный `.exe` без внешних DLL.

> **Важно на Windows:** перед повторным запуском `cargo otterbox` закрывайте предыдущее окно игры — Windows блокирует перезапись запущенного `.exe`.

---

## 3. Создание новой игры с нуля за 5 минут

Новая игра — это отдельный крейт рядом с папкой `engine/` (как `otterbox/`), который подключает движок по path-зависимостям. Папки `engine/games/` и `engine/game/` добавлены в `.gitignore` и в репозиторий не выкладываются.

### Шаг 1. Создайте папку `my_game/` рядом с `engine/`

### Шаг 2. Создайте `my_game/Cargo.toml`

```toml
[package]
name = "my_game"
version = "0.1.0"
edition = "2021"

[dependencies]
approximate = { path = "../engine/crates/approximate" }
# Опционально — внешняя консоль (если нужна):
# approx_console = { path = "../engine/crates/approx_console" }
```

### Шаг 3. Напишите минимальный `my_game/src/main.rs`

```rust
use approximate::prelude::*;

fn main() {
    approximate::env_logger::init();

    App::new(AppConfig {
        title: "My Game on approximate".to_string(),
        width: 1280,
        height: 720,
        fixed_hz: 60.0,
        threaded_simulation: true,
        show_debug_ui: true,      // встроенный egui-инспектор рендера
        enable_fly_camera: true,  // свободная камера (ПКМ + WASD)
    })
    // Собираем игру как конструктор из плагинов:
    .add_plugin(PhysicsPlugin::default())
    .on_setup(|ctx| {
        // 1. Загружаем меши и материалы на GPU
        let floor_mesh = ctx.renderer.assets.upload_mesh(ctx.device, &CpuMesh::cuboid(15.0, 0.5, 15.0));
        let box_mesh   = ctx.renderer.assets.upload_mesh(ctx.device, &CpuMesh::cuboid(0.5, 0.5, 0.5));
        let mat_floor  = ctx.renderer.assets.add_material(MaterialData::color(0.32, 0.36, 0.42));
        let mat_box    = ctx.renderer.assets.add_material(MaterialData::color(0.95, 0.52, 0.22));

        // 2. Камера
        ctx.world.ecs.spawn((
            Transform::from_xyz(0.0, 5.0, 10.0).looking_at(Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
            Camera::default(),
        ));

        // 3. Пол (статическое твёрдое тело)
        ctx.world.ecs.spawn((
            Transform::from_xyz(0.0, -0.5, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(15.0, 0.5, 15.0),
            MeshHandle(floor_mesh),
            MaterialHandle(mat_floor),
        ));

        // 4. Падающий физический куб
        ctx.world.ecs.spawn((
            Transform::from_xyz(0.0, 4.0, 0.0),
            RigidBody::dynamic(),
            Collider::cuboid(0.5, 0.5, 0.5),
            Velocity::ZERO,
            MeshHandle(box_mesh),
            MaterialHandle(mat_box),
        ));
    })
    .run()
    .expect("app error");
}
```

### Шаг 4. Запуск

```powershell
# Запуск из папки игры; для быстрой разработки — с динамической линковкой:
cd my_game
cargo run --features approximate/dynamic_linking
```

---

## 4. Сборка автономного `.exe` (чтобы скинуть другу)

Для примера — сборка игры `otterbox` (отдельный крейт в соседней папке `../otterbox`). Для передачи друзьям собирайте статический релиз **без** `dynamic_linking` из папки игры:

```powershell
cd ../otterbox
cargo build --release
```

Готовый файл появится по пути:
`../otterbox/target/release/otterbox.exe`

- Внутри уже вшиты все WGSL-шейдеры, движок, физика, сеть и консоль.
- Если игра загружает внешние `.glb` модели (как `examples/03_texel_splatting.rs`), положите их рядом с `.exe`.
- Для игры по сети друг запускает `.exe`, открывает консоль (`~` или `F1`) и вводит `connect <ваш_ip>:7777` (напрямую при проброшенном UDP-порте `7777` или через Radmin VPN / ZeroTier / Tailscale).
