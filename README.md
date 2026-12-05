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
- Этап 3: автозамена `Pause`/`ScrollLock`, worker, snapshot/restore буфера,
  `--correcttest`.
- Этап 4: доводка конфига (исключения процессов, монитор, тема/акцент,
  прозрачность, коды, звук/громкость, хоткеи), живая тема/DPI, ротация логов,
  опциональный трей.
- Этап 5 (релиз и приёмка) — впереди.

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
LangSwitcher --correcttest тест автозамены с edit-контролом и буфером
```

`--selftest` создаёт видимое тестовое окно и меняет раскладку только своему
потоку, затем восстанавливает исходную. `--hooktest` реально шлёт
`SendInput`-комбинации и требует остановленного старого `LangSwitcher.exe`;
запускать его вручную при готовности, а не в фоне. `--correcttest` тоже
инвазивный: создаёт edit-окно, меняет фокус/раскладку и временно подменяет
буфер, затем восстанавливает исходный. `--correcttest` перед каждым
сценарием заново активирует окно и EDIT через `AttachThreadInput` +
Alt-down/up разблокировку foreground и ждёт
`GetGUIThreadInfo().hwndFocus == edit` до 3 с; первый прогон не стартует на
окне без реального фокуса. `--dump-maps` и `--selftest` принудительно пишут
лог на уровне Info, даже если в конфиге `logging.level = "warn"`; сам конфиг
при этом не меняется.

## Конфиг и логи

Логи: `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log`, ротация по размеру
в `LangSwitcher.1.log`, `LangSwitcher.2.log` и т.д. (по умолчанию 1 МиБ × 3
файла). Пишутся только служебные события, длины и коды, без текста
пользователя; panic hook дописывает место паники.

Конфиг: `%APPDATA%\LangSwitcher\config.toml` — читается при запуске и по
`--reload`; отсутствующие поля берут значения по умолчанию, неизвестные
игнорируются, значения вне диапазона клампятся.

```toml
enabled = true
# basename exe без пути, без учёта регистра; поддерживаются `*` и `?`
excluded_processes = ["taskmgr.exe", "game*.exe"]

[indicator]
monitor = "foreground"   # foreground | cursor
theme = "auto"           # auto | light | dark
accent = "#0078D4"       # пусто = системный акцент
opacity = 245            # 30..255
min_visible_ms = 80      # 0..5000
hide_delay_ms = 150      # 0..5000
language_code = "ua"     # ua | uk | iso (iso = UK)
sound = true
volume = 100             # 0..100, программный gain

[corrector]
enabled = true
default_cyrillic = "ru"  # ru | uk
words_short = 1          # 1..50
words_long = 10          # 1..200
hotkey_short = "pause"   # pause | scroll_lock | disabled
hotkey_long = "scroll_lock"
selection_retries = 3
poll_attempts = 15
poll_ms = 20
selection_delay_ms = 40
key_delay_ms = 10
paste_delay_ms = 250

[tray]
enabled = false          # иконка в трее по умолчанию выключена

[logging]
level = "info"           # error | warn | info | debug | trace
max_bytes = 1048576      # 64 КиБ .. 128 МиБ
max_files = 3            # всего файлов, включая активный
```

Если `hotkey_short` и `hotkey_long` указывают на одну клавишу, длинный хоткей
отключается при валидации. При `enabled = false` хук не перехватывает
Win+Space и не трогает автозамену; `--quit`/`--reload` продолжают работать.

Числовые поля читаются в широком типе и клампятся после парсинга: например,
`opacity = 999` даёт 255, `volume = 999` — 100, отрицательные задержки — 0.
Одно вышедшее за диапазон число не сбрасывает остальные поля конфига в
дефолты.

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
- Живая тема/акцент: `WM_SETTINGCHANGE` с `ImmersiveColorSet` и
  `WM_DWMCOLORIZATIONCOLORCHANGED` перечитывают палитру и перерисовывают
  видимый индикатор; `WM_DPICHANGED` пересчитывает метрики, шрифт, размер и
  положение.
- Исключения процессов: если foreground exe совпал с `excluded_processes`,
  Win+Space не глотается (работает системный переключатель), индикатор не
  показывается, автозамена не запускается. LL-хук не делает `OpenProcess` и
  не аллоцирует: он только читает атомарный кэш, а при промахе просит
  UI-поток резолвить `HWND/PID` через `PostMessage`. Пока результат не готов,
  процесс считается неисключённым. `EVENT_SYSTEM_FOREGROUND` прогревает кэш
  заранее; `--reload` сбрасывает кэш и заново резолвит текущий foreground.
- Код украинского — `UA` по умолчанию; `language_code = "uk"` в конфиге вернёт
  `UK`.
- Клик `assets/click.wav` встроен в exe через `include_bytes!` и играется из
  памяти, временные файлы не создаются. `volume` масштабирует PCM в памяти,
  потому что `PlaySoundW` не имеет параметра громкости.
- Трей (`tray.enabled = true`) даёт меню с одним checkable-пунктом
  «Автозапуск» (галка = включена), «Перечитать конфиг» и «Выход». При
  выключенном трее иконки нет; при выходе иконка удаляется через
  `Shell_NotifyIcon(NIM_DELETE)`.
- Второй экземпляр находит первый по скрытому окну-контроллеру и шлёт ему
  `--reload`; `--quit`/`--reload` работают через то же окно.
- `Pause` — автозамена 1 слова, `ScrollLock` — 10 слов. Обе клавиши глотаются
  и срабатывают только на первый down; auto-repeat не создаёт очередь. Пока
  corrector worker не завершился, повторные нажатия игнорируются. При
  `corrector.enabled = false` клавиши не перехватываются и идут системе.
  Работа идёт в отдельном worker-потоке, UI/хук не блокируются.
- Автозамена сохраняет foreground/focus, отменяется при смене фокуса, выделяет
  слова `Ctrl+Shift+Left`, копирует `Ctrl+Insert`, конвертирует динамическими
  картами и вставляет `Shift+Insert`.
- Перед копированием снимается снимок буфера: текст, CF_DIB/CF_BITMAP,
  CF_HDROP, CF_ENHMETAFILE и custom HGLOBAL. Если часть форматов снять не
  удалось — text-only + warning. Если снимок вообще не удался, буфер не
  затирается.
- Буфер восстанавливается только если `GetClipboardSequenceNumber` не
  изменился после нашей вставки; иначе новое содержимое пользователя
  сохраняется.
- При shutdown corrector worker получает cancel и сам восстанавливает снимок
  буфера до выхода; UI не делает restore вслепую.
- Синглтон — `Local\LangSwitcher.SingleInstance`, автозагрузка — значение
  `LangSwitcher` в `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
  `--install`/`--uninstall` меняют реестр только по явной команде.

## Режимы hooktest

- `--hooktest` — полный режим: видимое тестовое окно, применение RU/EN/UA,
  проверка подавления системного тоггла и restore. Запускать только когда
  целевая игра/окно не в фокусе. Перед SendInput тест через
  `AttachThreadInput` забирает foreground и ждёт `GetForegroundWindow() ==
  test_window` до 3 с (шаг 30 мс); `AttachThreadInput` снимается guard'ом.
  Для обхода foreground-lock инжектится Alt down, выдерживается пауза 30 мс,
  вызывается `SetForegroundWindow`, Alt up уходит до `SetActiveWindow`/
  `SetFocus` и отпускается RAII-guard'ом даже при неудаче. Между попытками
  обрабатывается очередь сообщений окна; на таймауте в лог пишутся
  foreground/target/focused/thread и результаты последней попытки. Если
  активация не удалась — FAIL без SendInput. Полный hooktest не запускать,
  когда в foreground игра в exclusive-fullscreen.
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
  Другие процессы `LangSwitcher.exe` ищутся по имени через Toolhelp, свой PID
  исключается; при наличии в лог пишется реальный PID и путь, без хардкода
  конкретного PID. Если альтернативы нет, Win+Space пропускается.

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
- CF_PALETTE и owner-display форматы не снимаются отдельно; при неполном
  снимке остаётся text-only. CF_DIB обычно несёт палитру сам.
- Автозамена не запускается, если исходная/целевая раскладка не установлена;
  текст в этом случае не меняется.
- `--correcttest` и `--hooktest` инвазивные: не запускать во время игры/работы,
  если это не оговорено отдельно.
- `--correcttest` — one-shot CLI: если worker завис за hard-timeout, JoinHandle
  detach-ится (не join), процесс завершается; исходный буфер не восстанавливается
  поверх живого worker.
- В release-профиле `panic = "abort"`: если worker `--hooktest` паникует,
  процесс завершится аварийно, watchdog не перехватит. Worker не содержит
  паникующих путей; watchdog закрывает зависания, а не abort. Panic hook
  успевает записать место паники в лог до abort.
- Исключение по процессу не сработает для elevated-окна: `OpenProcess` с
  `PROCESS_QUERY_LIMITED_INFORMATION` может быть запрещён UIPI. В этом случае
  процесс считается неисключённым.
- Кэш исключений заполняется асинхронно. Если foreground сменился и кэш не
  успел прогреться, первое нажатие трактуется консервативно (не исключён);
  `EVENT_SYSTEM_FOREGROUND` обычно закрывает этот зазор до первого Win+Space. У UWP-приложений foreground-окно часто
  принадлежит `ApplicationFrameHost.exe`, а не самому приложению — исключение
  нужно задавать по фактическому exe foreground-окна.
- `volume` — программное масштабирование встроенного WAV, а не системный
  микшер: громкость других звуков не меняется.
- Новые `logging.max_bytes`/`max_files` применяются по `--reload`; уже
  открытый файл ротируется при следующей записи.
- Трей по умолчанию выключен. Для корректного закрытия меню скрытое окно
  временно становится foreground, после выбора возвращается предыдущее окно;
  обычный запуск и показ индикатора фокус не крадут.

## Проверки

```powershell
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
.\target\release\LangSwitcher.exe --selftest
```

`--hooktest` и `--hooktest --passive` запускать отдельно, при остановленном
старом экземпляре; passive можно запускать при игре в фокусе. `--correcttest`
запускать отдельно, когда можно временно отдать фокус и буфер.

## Структура

```text
src/
  main.rs              — точка входа, CLI, DPI awareness
  app.rs               — сборка, message loop, команды, shutdown, restore
  cli.rs               — аргументы и вывод в консоль/редирект
  logging.rs           — файловый логгер с ротацией и panic hook
  config.rs            — TOML-конфиг, дефолты и валидация
  selftest.rs          — безопасная проверка без хука
  test_focus.rs        — AttachThreadInput-активация тестовых окон
  hooktest.rs          — интеграционный тест хука с watchdog 90 с
  correcttest.rs       — тест автозамены с edit-контролом и буфером
  core/
    lang.rs            — Lang, Hkl, lang_of
    layouts.rs         — LayoutSet, collect_layouts, next_layout_for
    convert.rs         — карты VK+Shift → char, convert_text
    script.rs          — латиница/кириллица, выбор RU/UA
    corrector.rs       — направление, focus/sequence guards, worker автозамены
  platform/
    hook.rs            — WH_KEYBOARD_LL, атомарное состояние, swallow
    layout_apply.rs    — PostMessage + проверка + fallback
    controller.rs      — скрытое окно команд WM_APP
    exclusion.rs       — кэш исключений и резолв процесса в UI-потоке
    foreground_events.rs — warm-up кэша по EVENT_SYSTEM_FOREGROUND
    clipboard.rs       — snapshot/restore всех форматов, sequence guard
    input.rs           — SendInput-хелперы для выделения/копирования/вставки
    indicator/         — окно, GDI+ рендер, тема, DPI
    monitors.rs        — выбор монитора и масштаб
    process.rs         — basename exe, glob-исключения, имя процесса по PID
    sound.rs           — встроенный click.wav и программная громкость
    tray.rs            — опциональная иконка и меню трея
    single_instance.rs — мьютекс и команды первому экземпляру
    autostart.rs       — HKCU Run
docs/plans/            — план переписывания
assets/                — ресурсы (click.wav)
```
