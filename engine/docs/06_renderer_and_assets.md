# 06. Рендерер Texel Splatting, свет, небо, ассеты и `RenderPassNode`

Модуль [`approx_render`](../crates/approx_render) — независимый `wgpu 24` / WGSL рендерер. Он **ничего не знает о `hecs` или физике**: на вход он получает только чистый снимок [`RenderSnapshot`](../crates/approx_core/src/render_bridge.rs) из lock-free `TripleBuffer`.

---

## 1. Конвейер `TexelSplatting` vs `StandardForward`

Режим переключается на лету через `RenderConfig::mode`:

### Режим `RenderMode::TexelSplatting` (по умолчанию)
Реализация перспективно-стабильного 3D пиксель-арта в духе `dylanebert/texel-splatting` и `shallot`:
1. **Pass 0 — Shadow Map (`SHADOW_WGSL`):** 2048×2048 ортографическая карта теней от солнца (`Face::Back` + аппаратный `DepthBiasState` против peter-panning и shadow acne).
2. **Pass 1 — Cubemap G-Buffer (`GBUFFER_WGSL`):** захват сцены в мировые оси кубмапы (`cubemap_resolution` × `cubemap_resolution`, до 6 граней с frustum-отсечением невидимых граней) в `Albedo + Roughness`, `Normal + ObjectID`, `Depth32Float`.
3. **Pass 2A — Cubemap-Space Shading & Compute Compaction (`SPLAT_COMPACT_WGSL`):**
   - Для каждого непустого текселя вычисляется полное освещение: направленное солнце + 3×3 PCF мягкие тени + 3-зонное небесное освещение (зенит/горизонт/отскок земли) + до 16 динамических `PointLight` + дистанционный туман + Contact AO + фаски/контуры (depth + normal с deadzone против мерцания) + OKLab-постеризация + палитра/дизеринг.
   - Непустые тексели упаковываются в компактный storage buffer с инкрементом `DrawIndirectArgs` (пустое небо не рисуется вообще!).
4. **Pass 2B — Sky & World Grid (`SKY_BG_WGSL`):** процедурный атмосферный купол неба, солнечный диск + ореол и опциональная бесконечная сетка в HDR-буфер (`Rgba16Float`).
5. **Pass 3 — Indirect World-Space Splatting (`SPLAT_DRAW_WGSL`):** один `draw_indirect` рисует чистые планарные мировые квады (splats) с интерполированной камеры с аппаратным depth-тестом и детерминированным sub-ULP tie-breaker.
6. **Pass 4 — Post-Process (`POST_BLOOM_WGSL`):** 8-tap soft HDR bloom + ACES filmic tonemapping в целевой swapchain.
7. **Pass 5 — Overlay & Custom Passes:** debug-линии коллайдеров (`DebugLine`), пользовательские [`RenderPassNode`](../crates/approx_render/src/graph.rs) и `egui`-оверлей.

### Режим `RenderMode::StandardForward`
Прямой G-Buffer в разрешении экрана + `STYLIZE_WGSL` с тем же светом, тенями, небом, контурами и палитрами — удобно для A/B-сравнения и отладки ассетов.

---

## 2. Справочник `RenderConfig` и `SkyConfig`

Все поля [`RenderConfig`](../crates/approx_render/src/config.rs) можно менять **в реальном времени** из кода, `egui`-инспектора или `approx_console`:

| Поле `RenderConfig` | По умолчанию | Описание |
|---|---|---|
| `mode` | `TexelSplatting` | `TexelSplatting` или `StandardForward` |
| `cubemap_resolution` | `256` | Разрешение грани кубмапы (`64..=512`). Меньше = крупнее пиксели |
| `grid_snap_size` | `0.0` | Шаг привязки точки захвата кубмапы к сетке (м). `0.0` = без параллакс-дырок на близких гранях |
| `splat_scale` | `1.01` | Масштаб мирового квада текселя (`0.9..=1.5`) |
| `surface_align_splats` | `false` | Выравнивание квадов по нормали (`false` = идеально ровные грани без артефактов) |
| `lighting_mode` | `Cel` | `Flat`, `Cel` или `QuantizedPbr` |
| `shading_bands` | `6` | Количество ступенек квантования света (`1..=12`) |
| `oklab_posterize` | `true` | Перцептивно-равномерная постеризация в цветовом пространстве OKLab |
| `bloom_intensity` | `0.24` | Мягкое HDR-свечение (`0.0..=1.0`) |
| `shadows_enabled` | `true` | Тени от солнца 2048×2048 3×3 PCF |
| `sky` | `SkyPreset::Day` | Конфигурация неба и небесного освещения (`SkyConfig`) |
| `outline_enabled` | `true` | Контуры по глубине и нормалям |
| `outline_depth_threshold` | `0.16` | Порог скачка глубины для силуэтных контуров |
| `outline_normal_threshold` | `0.65` | Порог угла нормалей для рёбер |
| `outline_color` | `[0.06, 0.06, 0.10]` | Цвет контура (linear RGB) |
| `palette` | `PalettePreset::None` | Палитра: `None`, `Pico8`, `GameBoy`, `Sweetie16`, `Endesga16` |
| `dithering_strength` | `0.0` | Сила Bayer 4×4 дизеринга (`0.0` = чистый кадр без точек) |
| `show_grid` | `true` | Бесконечная мировая сетка на `y = 0` |
| `show_debug_lines` | `true` | Отрисовка `DebugLine` и wireframe-коллайдеров |
| `clear_color` | `[0.025, 0.020, 0.014]` | Цвет фона при `sky.enabled = false` |

### Пресеты неба (`SkyPreset`) и источники света

```rust
render_config.sky = SkyConfig::preset(SkyPreset::Sunset);
// Доступны: Day, Sunset, Dusk, Night, Overcast, Amber

// Тонкая настройка солнца и атмосферы:
render_config.sky.sun_elevation_deg = 32.0;
render_config.sky.sun_azimuth_deg = 45.0;
render_config.sky.sky_light_intensity = 0.8;
render_config.sky.fog_density = 0.20;
```

Динамические источники света в ECS (до 16 `PointLight` на кадр):
```rust
world.ecs.spawn((
    Transform::from_xyz(2.0, 2.5, -1.0),
    Light {
        kind: LightKind::Point { range: 12.0 },
        color: Vec3::new(1.0, 0.65, 0.25),
        intensity: 3.5,
    },
));
```

---

## 3. Ассеты: процедурные меши и `glTF / GLB`

Все процедурные меши в [`CpuMesh`](../crates/approx_render/src/assets.rs) имеют проверенную внешнюю CCW-обмотку треугольников:

- `CpuMesh::cuboid(hx, hy, hz)`
- `CpuMesh::sphere(radius, rings, sectors)`
- `CpuMesh::capsule_y(half_height, radius, hemi_rings, sectors)`
- `CpuMesh::cylinder(half_height, radius, sectors)`
- `CpuMesh::plane(half_size)`
- `CpuMesh::from_parts(vertices, indices)` — произвольная геометрия.

### Загрузка `.glb` / `.gltf` моделей

`load_gltf_merged(path, target_max_extent)` рекурсивно обходит иерархию узлов glTF, запекает трансформации и PBR `base_color_factor` в цвета вершин, центрирует модель и опционально нормализует размер:

```rust
let cpu_mesh = load_gltf_merged("steam_turbine.glb", Some(3.0))?;
let mesh_handle = ctx.renderer.assets.upload_mesh(ctx.device, &cpu_mesh);
let mat_white = ctx.renderer.assets.add_material(MaterialData::color(1.0, 1.0, 1.0));

ctx.world.ecs.spawn((
    Transform::from_xyz(0.0, 2.0, 0.0),
    MeshHandle(mesh_handle),
    MaterialHandle(mat_white),
));
```

---

## 4. Кастомные GPU-проходы (`RenderPassNode`) и WGSL Hot-Reload

### Расширение рендера без правки ядра

Реализуйте трейт [`RenderPassNode`](../crates/approx_render/src/graph.rs) и добавьте свой проход в `ctx.renderer.add_custom_pass(...)` внутри `on_setup`:

```rust
struct MyPostOverlayPass { /* ваши wgpu pipeline / bind groups */ }

impl RenderPassNode for MyPostOverlayPass {
    fn name(&self) -> &'static str {
        "my_game::custom_overlay"
    }

    fn enabled(&self, config: &RenderConfig) -> bool {
        config.mode == RenderMode::TexelSplatting
    }

    fn execute(&mut self, encoder: &mut wgpu::CommandEncoder, ctx: &RenderPassContext<'_>) {
        // Рисуем прямо поверх ctx.target_view с доступом к ctx.depth_view, ctx.snapshot и ctx.assets
    }
}

// В App::on_setup:
ctx.renderer.add_custom_pass(Box::new(MyPostOverlayPass { /* ... */ }));
```

### Hot-Reload шейдеров (фича `hot-reload`)

Если вы разрабатываете кастомные `.wgsl`-файлы, подключите `approx_render::ShaderHotReloader::watch(dir)` — при сохранении файла в редакторе он автоматически уведомит рендерер о необходимости перекомпиляции пайплайна без перезапуска игры.
