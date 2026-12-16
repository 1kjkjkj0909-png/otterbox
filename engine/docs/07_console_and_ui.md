# 07. Внешняя консоль (`approx_console`) и пользовательский UI

Крейт [`approx_console`](../crates/approx_console) **намеренно не встроен в ядро движка**. Это отдельный переиспользуемый модуль в стиле минималистичного ретро-CRT терминала, который можно подключить к любой игре на `approximate` за 15 строк кода и полностью перекрасить или расширить своими командами.

---

## 1. Подключение к любой игре через `App::on_overlay`

1. Добавьте `approx_console` в `Cargo.toml` вашей игры:
   ```toml
   [dependencies]
   approximate = { path = "../../crates/approximate" }
   approx_console = { path = "../../crates/approx_console" }
   ```
2. Создайте `Console` и подключите его в `.on_overlay(...)`:
   ```rust
   use approx_console::{
       draw_console_ui, CommandEnv, Console, ConsoleTelemetry, ConsoleTheme,
   };
   use approximate::prelude::*;

   let mut console = Console::new("MY_GAME")
       .with_theme(ConsoleTheme::amber()) // или green(), cyan(), mono()
       .with_open(false);

   App::new(AppConfig {
       show_debug_ui: false, // отключаем стандартный инспектор, оставляя только свою консоль
       ..Default::default()
   })
   .on_overlay(move |egui_ctx, octx| {
       // Раскладко-независимое открытие на `~` (или `ё`) и `F1`:
       if octx.just_pressed_keys.iter().any(|k| matches!(k, KeyCode::Backquote | KeyCode::F1)) {
           console.toggle();
       }

       let mut status = "RUNNING".to_string();
       let telemetry = ConsoleTelemetry {
           fps: octx.telemetry.fps,
           frame_ms: octx.telemetry.frame_ms,
           tick: octx.telemetry.tick,
           tick_ms: octx.telemetry.tick_ms,
           instances: octx.render_stats.instances_drawn,
           cube_faces: octx.render_stats.visible_cubemap_faces,
           render_summary: format!("{:?}", octx.render_config.mode),
           net_summary: None,
       };

       let mut env = CommandEnv {
           render_config: Some(octx.render_config),
           draw_colliders: Some(octx.draw_colliders),
           request_exit: &mut octx.request_exit,
           status_tag: &mut status,
       };

       draw_console_ui(egui_ctx, &mut console, &telemetry, &mut env, Some("[~]"));

       // Блокируем игровой WASD/камеру, пока консоль открыта!
       octx.capture_input = console.open;
   })
   .run()?;
   ```

---

## 2. Регистрация своих команд с умным автодополнением

Консоль поддерживает иерархическое автодополнение аргументов (`Tab`, `↑`/`↓`, клик мышкой и живая строка `SYNTAX:`):

```rust
use approx_console::filter_items;

// Простая команда без аргументов:
console.register("god", "god", "Toggle invulnerability", |_args, ctx| {
    ctx.ok("GOD MODE TOGGLED");
});

// Команда с автодополнением подкоманд и аргументов:
console.register_with_completer(
    "spawn",
    "spawn <box|ball|rain> [count]",
    "Spawn physics objects in front of player",
    |prev_args, prefix| match prev_args.len() {
        0 => filter_items(
            prefix,
            &[
                ("box", "Dynamic physics cube"),
                ("ball", "Bouncy sphere"),
                ("rain", "36 cubes from sky"),
            ],
            false,
        ),
        1 => filter_items(prefix, &[("1", "Single"), ("10", "Stack of 10")], true),
        _ => Vec::new(),
    },
    move |args, ctx| {
        let kind = args.first().copied().unwrap_or("box");
        let count: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
        ctx.ok(format!("Spawned {count} x {kind}"));
    },
);
```

---

## 3. Встроенные команды `approx_console`

| Команда | Описание |
|---|---|
| `help [cmd]` | Список команд или справка по конкретной команде |
| `clear` | Очистить лог консоли |
| `fps [on\|full\|off]` | Включить/переключить постоянный ретро-HUD с FPS/Frame/Tick/Net в углу экрана |
| `theme <amber\|green\|cyan\|mono\|rgb R G B>` | Мгновенно сменить цветовую схему CRT |
| `colliders [on\|off]` | Показать/скрыть wireframe-коллайдеры физики |
| `render mode <splat\|forward>` | Переключить `TexelSplatting` ↔ `StandardForward` |
| `render res <64..512>` | Разрешение грани кубмапы |
| `render snap <0.0..4.0>` | Шаг привязки сетки (`0.0` = без параллакс-дырок) |
| `render splat <0.8..2.0>` | Масштаб мировых квадов текселей |
| `render light <flat\|cel\|pbr>` | Модель освещения |
| `render bands <1..12>` | Ступеньки Cel-освещения / постеризации |
| `render oklab <on\|off>` | OKLab-постеризация |
| `render bloom <0.0..1.0>` | Мягкий HDR bloom |
| `render shadows <on\|off>` | Тени от солнца 2048×2048 |
| `render outline <on\|off>` | Контуры по глубине и нормалям |
| `render palette <none\|pico8\|gameboy\|sweetie16\|endesga16>` | Палитра квантования |
| `render dither <0.0..0.25>` | Bayer 4×4 дизеринг |
| `render grid <on\|off>` | Мировая сетка |
| `sky <day\|sunset\|dusk\|night\|overcast\|amber\|on\|off>` | Пресеты неба и небесного освещения |
| `sky sun <elev> [azim]` | Угол высоты и азимут солнца |
| `sky fog <0.0..1.0>` | Плотность атмосферного тумана |
| `sky light <0.0..2.0>` | Сила небесного освещения |
| `quit` / `exit` | Закрыть приложение |

---

## 4. Кастомный дизайн и HUD без консоли

- Поменяйте палитру консоли полностью через `ConsoleTheme { bg, panel_bg, primary, dim, bright, error, ok, warn, .. }` или `ConsoleTheme::from_rgb(r, g, b)`.
- Если вам нужен собственный игровой HUD (полоска здоровья, инвентарь, главное меню), просто рисуйте его через `egui` внутри `App::on_overlay` — движок передаёт вам готовый `&egui::Context` и [`OverlayContext`](../crates/approx_app/src/runner.rs) с `render_config`, `render_stats`, `telemetry`, `just_pressed_keys`, `capture_input` и `request_exit`.
- Если `approx_console` используется в headless-инструменте без `approx_render`, отключите фичу `render-commands` (`default-features = false`).
