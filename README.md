# otterbox

Игра **otterbox** и игровой движок **approximate** в одном репозитории с разделением на две папки.

## Структура

| Папка | Что внутри |
|---|---|
| [`engine/`](engine) | Игровой движок **approximate**: Rust workspace из 8 крейтов (`crates/`), документация (`docs/`), примеры (`examples/`) |
| [`otterbox/`](otterbox) | Код игры **otterbox**: отдельный Rust-крейт, подключает движок по path-зависимостям (`../engine/crates/*`) |

Вложенные тестовые игры внутри движка (`engine/games/`, `engine/game/`) в репозиторий не попадают — они перечислены в [`.gitignore`](.gitignore).

## Требования

- Rust (stable, проверено на `rustc 1.99.1`, edition 2021)
- GPU с Vulkan / DirectX 12 / Metal (для запуска игры и GPU-тестов движка)

## Быстрый старт

```powershell
# Запустить игру (обычная статическая сборка)
cd otterbox
cargo run

# Или из папки движка — быстро, с динамической линковкой (алиас cargo otterbox)
cd ../engine
cargo otterbox

# Проверить движок
cargo dev-check
cargo test --workspace
```

При запуске открывается главное меню в стиле янтарного терминала. Нажмите **Играть**,
затем выберите карту из прокручиваемого списка — одиночная игра начнётся сразу.
Кнопка **Назад** возвращает к главному меню; **Выйти** закрывает игру.
Во время игры кнопка **MENU [ESC]** или `Esc` завершает текущую сессию и возвращает в меню.

Консоль по-прежнему доступна через `~` (или `F1`): команды `test`, `host 7777`
и `connect` запускают сессию без выбора в меню, а `stop` возвращает в меню.

## Релизная сборка игры

```powershell
cd otterbox
cargo build --release
# готовый файл: otterbox\target\release\otterbox.exe
```

## Документация движка

Подробные гайды — в [`engine/docs/`](engine/docs), начиная с [`01_getting_started.md`](engine/docs/01_getting_started.md).
