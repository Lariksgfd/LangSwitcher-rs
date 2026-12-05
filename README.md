# LangSwitcher (Rust)

Переписывание C++-версии LangSwitcher на Rust: глобальный `Win+Space` для
переключения раскладки, индикатор выбора языка, звук, автозагрузка и синглтон.
Без GUI-фреймворков — только Win32 и GDI+.

Полный план: [docs/plans/2026-12-05-langswitcher-rust.md](docs/plans/2026-12-05-langswitcher-rust.md).

## Статус

- Этап 0: каркас, CLI, файловый логгер.
- Этап 1: чистое ядро — раскладки, динамическая карта конвертации, конфиг TOML.
- Этап 2: `WH_KEYBOARD_LL`, применение раскладки, индикатор (GDI+, DWM,
  DPI, тема/акцент), звук, синглтон, автозагрузка, `--selftest`/`--hooktest`.
- Этап 3 (автозамена `Pause`/`ScrollLock`) — впереди; сейчас эти клавиши
  не перехватываются.

## Сборка

Требования: Rust 1.97.1 MSVC, Windows 11 x64. Static CRT включён через
`.cargo/config.toml`.

```powershell
cargo build --release
```

Готовый бинарник: `target\release\LangSwitcher.exe`.

## Аргументы

```text
LangSwitcher               запустить в фоне
LangSwitcher --version     показать версию
LangSwitcher --help        показать справку
LangSwitcher --quit        остановить работающий экземпляр
LangSwitcher --reload      перечитать конфиг
LangSwitcher --install     добавить в автозагрузку HKCU\Run
LangSwitcher --uninstall   убрать из автозагрузки
LangSwitcher --dump-maps   выгрузить карты раскладок в лог (диагностика)
LangSwitcher --selftest    проверить индикатор и раскладки без хука
LangSwitcher --hooktest    полный интеграционный тест хука (видимое окно)
LangSwitcher --hooktest --passive  тихий тест без окна, фокуса и смены раскладки
```

`--selftest` создаёт видимое тестовое окно и меняет раскладку только своему
потоку, затем восстанавливает исходную. `--hooktest` реально шлёт
`SendInput`-комбинации и требует остановленного старого `LangSwitcher.exe`;
запускать его вручную при готовности, а не в фоне.

Логи: `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log`.
Конфиг: `%APPDATA%\LangSwitcher\config.toml` — читается при запуске и по
`--reload`; отсутствующие поля берут значения по умолчанию, неизвестные
игнорируются.

## Поведение

- `Win+Space`: EN ↔ RU, из UA/другой — RU. Комбинация глотается, системный
  переключатель и индикатор Windows не появляются.
- `Shift+Win+Space`: UA, если украинская раскладка установлена. Если её нет,
  текущая раскладка не меняется.
- Повторный `Space` при зажатом `Win` листает от уже подсвеченного языка.
- `Win` отпущен — индикатор скрывается; `min_visible_ms` не даёт ему мигнуть.
- Страховочный таймер скрывает индикатор через 2000 мс, даже если Win-up
  потерян или хук отключён.
- Проверка применения раскладки идёт в короткоживущем worker-потоке, UI-поток
  и LL-хук не блокируются на `Sleep`.
- Новый запрос или restore отменяет старую проверку по номеру поколения;
  при shutdown активные worker'ы дожидаются завершения.
- Успех применения и restore проверяется по точному `HKL`, а не только по
  языку.
- Индикатор: layered/topmost/toolwindow/noactivate/click-through, центр
  foreground-монитора (или монитора под курсором по конфигу), DWM rounded
  corners, тема `AppsUseLightTheme`, акцент из
  `HKCU\Software\Microsoft\Windows\DWM\AccentColor`, Segoe UI, DPI-масштаб.
- Код украинского — `UA` по умолчанию; `language_code = "uk"` в конфиге вернёт
  `UK`.
- Клик `assets/click.wav` встроен в exe через `include_bytes!` и играется из
  памяти, временные файлы не создаются.
- Второй экземпляр находит первый по скрытому окну-контроллеру и шлёт ему
  `--reload`; `--quit`/`--reload` работают через то же окно.
- Синглтон — `Local\LangSwitcher.SingleInstance`, автозагрузка — значение
  `LangSwitcher` в `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
  `--install`/`--uninstall` меняют реестр только по явной команде.

## Режимы hooktest

- `--hooktest` — полный режим: видимое тестовое окно, применение RU/EN/UA,
  проверка подавления системного тоггла и restore. Запускать только когда
  целевая игра/окно не в фокусе.
- `--hooktest --passive` — тихий режим: не создаёт и не показывает тестовое
  окно, не вызывает `SetForegroundWindow`/`ShowWindow(SW_SHOW)`, не показывает
  индикатор, не играет звук и не применяет раскладку. Реально шлёт
  `SendInput` Win+Space (и Shift+Win+Space, если UA установлена) в текущий
  foreground (dummy VK 0xE8 остаётся в боевом хуке), проверяет, что HKL не
  изменился, а рассчитанный target совпал с правилами. Watchdog — 90 с. Если
  HKL всё же изменился, режим пишет FAIL и пытается вернуть исходный HKL.
  Перед каждой комбинацией проверяется captured foreground; при его смене
  combo не отправляется, restore чужого окна не выполняется, итог — FAIL.
  Если ни одной цели нет, режим пишет SKIP/FAIL и возвращает код 1.
  Старый PID 13588 не трогается; при его наличии в логе будет предупреждение
  о возможных двух хуках. Если альтернативы нет, Win+Space пропускается.

`--passive` не переключает фокус. Запускать его нужно тогда, когда нужное окно
уже находится в foreground (например, из фонового лаунчера/задачи); если
запустить из консоли, тестом станет консоль, а не игра.

## Известные ограничения

- Старый C++ `LangSwitcher.exe` держит тот же мьютекс и хук. Перед запуском
  Rust-версии его нужно остановить; иначе новая копия выйдет как второй
  экземпляр и только отправит `reload`.
- Elevated-окна и UIPI: `PostMessage`/`SendInput` могут блокироваться, как в
  C++-версии (Task Manager, elevated-игры).
- Exclusive fullscreen: индикатор может не отрисоваться; borderless надёжнее.
- UWP/CoreWindow и некоторые античиты могут игнорировать LL-хук.
- `--hooktest --passive` всё равно отправляет реальные Win+Space/Shift+Win+Space
  в foreground-окно; античиты/UIPI могут их блокировать, и тогда тест честно
  упадёт. Фокус он не меняет.
- На Windows 10 нет DWM rounded corners — окно будет прямоугольным.
- Автозамена `Pause`/`ScrollLock` появится на Этапе 3.
- В release-профиле `panic = "abort"`: если worker `--hooktest` паникует,
  процесс завершится аварийно, watchdog не перехватит. Worker не содержит
  паникующих путей; watchdog закрывает зависания, а не abort.

## Проверки

```powershell
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
.\target\release\LangSwitcher.exe --selftest
```

`--hooktest` и `--hooktest --passive` запускать отдельно, при остановленном
старом экземпляре; passive можно запускать при игре в фокусе.

## Структура

```text
src/
  main.rs              — точка входа, CLI, DPI awareness
  app.rs               — сборка, message loop, команды, shutdown, restore
  cli.rs               — аргументы и вывод в консоль/редирект
  logging.rs           — файловый логгер
  config.rs            — TOML-конфиг, дефолты и валидация
  selftest.rs          — безопасная проверка без хука
  hooktest.rs          — интеграционный тест хука с watchdog 90 с
  core/
    lang.rs            — Lang, Hkl, lang_of
    layouts.rs         — LayoutSet, collect_layouts, next_layout_for
    convert.rs         — карты VK+Shift → char, convert_text
    script.rs          — латиница/кириллица, выбор RU/UA
  platform/
    hook.rs            — WH_KEYBOARD_LL, атомарное состояние, swallow
    layout_apply.rs    — PostMessage + проверка + fallback
    controller.rs      — скрытое окно команд WM_APP
    indicator/         — окно, GDI+ рендер, тема, DPI
    monitors.rs        — выбор монитора и масштаб
    sound.rs           — встроенный click.wav
    single_instance.rs — мьютекс и команды первому экземпляру
    autostart.rs       — HKCU Run
docs/plans/            — план переписывания
assets/                — ресурсы (click.wav)
```
