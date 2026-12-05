# LangSwitcher Rust Rewrite — Implementation Plan

**Goal:** Полный порт C++ LangSwitcher на Rust с паритетом по поведению и улучшениями (конвертация, буфер, DPI, тема, конфиг, надёжность), без GUI-фреймворка.

**Architecture:** Один бинарный Rust-крейт, Win32 + GDI+ через crate `windows 0.62.2`. Низкоуровневый клавиатурный хук только ставит атомарные флаги и шлёт сообщения; вся работа (применение раскладки, индикатор) — в UI-потоке; автозамена — в отдельном worker-потоке. Чистая логика (раскладки, конвертация, конфиг) отделена от Win32 и покрыта unit-тестами.

**Tech Stack:** Rust 1.97.1 MSVC, edition 2024, `windows = 0.62.2`, `serde` + `toml`, `log`, `thiserror`. GDI+ для рендера. Static CRT, release LTO/strip. Никаких egui/tauri/electron.

## Global Constraints

- Проект: `D:\Programing\rust\projects\LangSwitcher` (папка уже создана).
- Старый C++ проект (только читать, не менять): `D:\Programing\C++\project\LangSwitcher`.
- Бинарь: `LangSwitcher.exe`, процесс `LangSwitcher.exe`.
- Windows 11 (build 26300), x86_64-pc-windows-msvc.
- Старое приложение сейчас запущено (PID 13588) и держит хук; не убивать без координации с оркестратором.
- Текстовые файлы создавать/править только инструментами `write`/`edit`, не через PowerShell. PowerShell — только сборка/тесты/файловые операции/бинарники.
- Секреты, токены, чужие персональные данные не писать.
- Не логировать текст, который печатает пользователь; только длины, имена языков, коды ошибок.
- Никаких заглушек, `todo!()`, мёртвых кнопок и «потом допишу» в сдаваемом коде.
- Каждый этап заканчивается сборкой, тестами и git-коммитом.
- Сабы: только бюджетная модель (flash/Hydrogen), без дорогих моделей. Кодер и тестер — две постоянные сессии, не создавать новых на каждый этап.

## 1. Reference: что делает C++-версия

### 1.1 Переключение

- Глобальный `WH_KEYBOARD_LL` хук.
- `Win+Space` полностью глотается (`return 1` на down и up), системный переключатель и системный индикатор не появляются.
- `Win+Space`: RU ↔ EN. Из UK — всегда RU. Из None/другого — RU.
- `Shift+Win+Space`: UK, если установлен; если UK нет — текущий не меняется.
- Применение раскладки — на **Space down** (финальный код, не старый HANDOFF):
  - `PostMessageW(fg, WM_INPUTLANGCHANGEREQUEST, 1, hkl)` (wParam=1, `INPUTLANGCHANGE_SYSCHARSET`, важно для CEF/Chromium);
  - то же для `GetGUIThreadInfo(fg_tid).hwndFocus`, если это не fg;
  - `ActivateKeyboardLayout(hkl, KLF_SETFORPROCESS)` для своего потока (реально foreground меняет posted message, не этот вызов);
  - `AttachThreadInput` НЕ использовать: он был удалён после крашей в программах.
- Перед переключением отправляется dummy `VK 0xE8` (press+release), чтобы Win не считался нажатым в одиночку и не открывал Пуск.
- Состояние: `win_down`, `shift_down`, `space_held` по событиям; на Space down дополнительная сверка через `GetAsyncKeyState` от залипших Win/Shift.
- `Win up` сбрасывает `space_held` и скрывает индикатор.
- Пока Win зажат, повторный Space листает дальше (следующий target считается от `g_highlight`).
- Если Win не зажат при показе — страховочный таймер скрытия 150 мс.
- Injected-события в боевом режиме пропускаются; в тестовом режиме обрабатываются.

### 1.2 Индикатор

- Окно: `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT`, `WS_POPUP`.
- `SetLayeredWindowAttributes(..., 245, LWA_ALPHA)`.
- DWM `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND` (Win11; на Win10 fallback).
- Позиция — центр монитора под курсором.
- Размер: 140 × (16 + 28 × N), строка 28 px, отступ 8 px.
- Фон/рамка/текст зависят от `AppsUseLightTheme`; акцент — `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (0xAABBGGRR, читать как RGB).
- Выбранный язык: GDI+ скруглённый прямоугольник радиуса 4 px акцентным цветом, белый текст.
- Остальные: обычный цвет текста.
- Шрифт: Segoe UI, высота -15, `DrawTextW` по центру.
- Код языка: `GetLocaleInfoW(LOWORD(hkl), LOCALE_SISO639LANGNAME2)`, верхний регистр.
- Показ: `ShowWindow(SW_SHOWNA)`, `InvalidateRect`, `UpdateWindow`.
- Скрытие: `ShowWindow(SW_HIDE)`, сброс highlight.
- `WM_MOUSEACTIVATE` → `MA_NOACTIVATE`; `WM_NCHITTEST` → `HTTRANSPARENT`.
- Тема/акцент читаются один раз при старте (в Rust — улучшить: живая реакция).

### 1.3 Автозамена

- `Pause` → 1 слово, `ScrollLock` → 10 слов; хук глотает эти клавиши и шлёт `WM_APP_CORRECT`.
- Отпускает Win/Alt/Ctrl/Shift (SendInput keyup).
- `Ctrl+Shift+Left` × N → выделение.
- `Ctrl+Insert` → копирование; poll буфера до 15×20 мс.
- Если пусто — до 3 ретраев выделения.
- Считает латинские и кириллические буквы; `toRu = enCount >= cyrCount`.
- Конвертирует посимвольно по трём строкам EN/RU/UK; кладёт результат в буфер.
- Переключает раскладку (`WM_APP_SWITCH`), затем `Shift+Insert` → вставка.
- Через 250 мс восстанавливает старый текст буфера.
- Всё выполняется в `WndProc` (UI-поток), с `Sleep` — это блокирует message loop и может тормозить хуки.

### 1.4 Инфраструктура

- Автозагрузка: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, значение `LangSwitcher`, путь в кавычках.
- `--install` / `--uninstall`.
- Синглтон: `CreateMutexW(L"Local\\LangSwitcher.SingleInstance")`, вторая копия молча выходит.
- `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`.
- Лог: `%TEMP%\LangSwitcher.log`, `fprintf`, flush.
- `--selftest`: индикатор show/hide, применение RU/EN/UK к своему окну, restore.
- `--hooktest`: своё тестовое окно, установка хука, SendInput комбинаций, ретраи, watchdog 90 с, проверка подавления системного тоггла, restore.
- Сборка: MinGW g++, `-O2 -static -mwindows`, ресурс `click.wav`.
- В репо лежит готовый exe (исторически), README.

## 2. Известные баги и слабости C++ (что обязательно исправить)

1. **Рассинхронизация карты конвертации.** EN-строка и RU/UK-строки разной длины: в RU/UK после нижнего ряда есть `ё`, в EN бэктика нет. Верхний регистр и часть символов съезжают.
   - Проверено на машине через `ToUnicodeEx`: `ghbdtn` → `привет` работает, `GHBDTN` — нет; `~ @ # &` уезжают.
   - Rust: не параллельные строки, а карта `VK+Shift → char`, собранная из реальных раскладок.
2. **UK/RU путаются.** Если UK установлен, конвертация в кириллицу всегда идёт по UK-карте, а раскладка переключается на RU.
3. **Буфер обмена уничтожается.** Сохраняется только текст; картинки/файлы/HTML теряются. Восстановление через 250 мс может затереть новое содержимое.
4. **Автозамена блокирует UI-поток.** `Sleep` в `WndProc` → задержки хука и всей клавиатуры.
5. **Мёртвый код:** `TIMER_FALLBACK` не ставится, `MIN_VISIBLE_MS`/`g_shownAt` не используются, `CloseStrayWindows` пустая.
6. **Тема/акцент читаются один раз; DPI не масштабируется.**
7. **Нет выхода/настроек:** только Диспетчер задач, нет конфига, нет `--quit`.
8. **`g_highlight` может рассинхрониться** при внешней смене раскладки.
9. **Если альтернативы нет, Win+Space всё равно глотается.**
10. **Тесты хрупкие:** реальный SendInput, зависимость от ShellExperienceHost/меню Пуск/пользователя за ПК.

## 3. Целевая структура Rust

```
src/
  main.rs              — WinMain, CLI, инициализация, message loop
  app.rs               — сборка приложения, Command, shutdown
  cli.rs               — аргументы, --help/--quit/--reload, attach console
  config.rs            — TOML, дефолты, валидация, пути
  logging.rs           — файловый логгер, ротация, panic hook
  core/
    lang.rs            — Lang, Hkl, LangOf, метки EN/RU/UA
    layouts.rs         — LayoutSet, CollectLayouts, NextLayoutFor, режимы
    convert.rs         — динамические карты VK+Shift, convert_text
    script.rs          — латиница/кириллица, выбор целевого языка
    corrector.rs       — сценарий выделения/копирования/вставки
  platform/
    hook.rs            — WH_KEYBOARD_LL, состояние, swallow
    layout_apply.rs    — PostMessage + проверка + ретраи
    indicator/
      mod.rs           — окно, позиция, показ/скрытие, таймеры
      render.rs        — GDI+ отрисовка, кэш кистей/шрифта
      theme.rs         — тема, акцент, DPI, метрики
    tray.rs            — опциональный трей (по умолчанию off)
    autostart.rs       — HKCU Run
    single_instance.rs — мьютекс + команда существующему экземпляру
    clipboard.rs       — снимок форматов, restore, sequence check
    input.rs           — SendInput-хелперы, тегированные инъекции
    sound.rs           — встроенный WAV
    monitors.rs        — выбор монитора, DPI
  selftest.rs
  hooktest.rs
  correcttest.rs
```

### 3.1 Потоки

```
LL hook (главный поток: только атомики + PostMessage)
        │
        ▼
UI-поток: окно индикатора, трей, применение раскладки, звук
        │
        └── corrector worker: буфер, SendInput, конвертация
                └── PostMessage обратно: переключить/показать/скрыть
```

- В хуке никакого GDI, логов, `OpenProcess`, буфера и аллокаций.
- Автозамена — отдельный поток; UI не блокируется.
- Применение раскладки — из UI-потока, проверка/ретраи — короткоживущий worker или таймер.

### 3.2 Ключевые интерфейсы (держать согласованными)

```rust
pub enum Lang { En, Ru, Uk, Other }

pub struct LayoutSet {
    pub en: Option<Hkl>,
    pub ru: Option<Hkl>,
    pub uk: Option<Hkl>,
}

pub fn lang_of(hkl: Hkl) -> Lang;
pub fn next_layout_for(set: &LayoutSet, current: Hkl, shift: bool) -> Hkl;

pub struct Config { /* serde structs */ }
impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError>;
    pub fn default_path() -> PathBuf;
    pub fn validate(&mut self);
}

pub struct LayoutMap { /* VK+Shift → char, char → VK+Shift */ }
pub fn build_layout_map(hkl: Hkl) -> LayoutMap;
pub fn convert_text(text: &str, source: &LayoutMap, target: &LayoutMap) -> String;

pub enum Command {
    Switch(Hkl),
    Show(Hkl),
    Hide,
    Correct { words: usize },
    ReloadConfig,
    Quit,
}
```

- `Hkl` — обёртка над `isize`/`HKL`; не тащить сырые указатели в чистую логику.
- `Lang::Other` — всё, что не EN/RU/UK.
- `NextLayoutFor` классический режим: shift → UK; UK/None → RU; RU → EN; иначе → RU; отсутствующие раскладки не выбирать.
- `Command` передаётся через `PostMessageW` (`WM_APP+...`) с `WPARAM/LPARAM`; без heap-аллокаций в хуке.

### 3.3 Зависимости

```toml
[dependencies]
windows = { version = "0.62.2", features = [ ... ] }
serde = { version = "1", features = ["derive"] }
toml = "1"
log = "0.4"
thiserror = "2"
```

- `windows` features: `Win32_Foundation`, `Win32_UI_WindowsAndMessaging`, `Win32_UI_Input_KeyboardAndMouse`, `Win32_UI_Shell`, `Win32_UI_HiDpi`, `Win32_Graphics_Gdi`, `Win32_Graphics_GdiPlus`, `Win32_Graphics_Dwm`, `Win32_System_Registry`, `Win32_System_Threading`, `Win32_System_LibraryLoader`, `Win32_System_Memory`, `Win32_System_DataExchange`, `Win32_System_Console`, `Win32_Media_Audio`.
- Проверить компиляцию; если какой-то feature отсутствует/называется иначе — исправить по фактическому API 0.62.2.

### 3.4 Поведение 1:1 (приёмка)

- `Win+Space`: RU ↔ EN, из UK → RU, из другого → RU; системный тоггл подавлен.
- `Shift+Win+Space`: UK, если установлен.
- Применение на Space down, скрытие на Win up, повторный Space листает.
- Индикатор: topmost, не крадёт фокус, click-through, центр монитора, тёмная/светлая тема, акцент, коды языков, звук.
- `Pause` — 1 слово, `ScrollLock` — 10 слов.
- Автозагрузка, синглтон, 0% CPU в простое, без консоли, процесс `LangSwitcher.exe`.
- `--selftest`, `--hooktest` с кодами 0/1 и логом.

### 3.5 Улучшения

**P0 (паритет):** динамическая карта конвертации; корректный выбор RU/UK; проверка применения раскладки; автозамена в worker; рабочий min-visible; нормальные тесты.

**P1:** снимок буфера (текст/картинки/CF_HDROP/HGLOBAL; restore только если sequence number не изменился); конфиг TOML; живая тема/акцент/DPI; `UA` вместо `UK` (настраиваемо); исключения процессов; `--quit`/`--reload`; логи с ротацией; опциональный трей (по умолчанию off); `--correcttest`.

**P2 (после паритета):** цикл по всем раскладкам, анимация, GUI настроек, иконка/версия exe, полный OLE-снимок, автообновление (не сейчас).

## 4. Этапы

### Этап 0. Каркас и сборка
**Файлы:** `Cargo.toml`, `.cargo/config.toml`, `.gitignore`, `assets/click.wav`, `README.md`, `docs/plans/2026-12-05-langswitcher-rust.md`, `src/main.rs`, `src/cli.rs`, `src/logging.rs`.

- Скопировать план из `C:\Users\larik\AppData\Local\Temp\opencode\langswitcher-rust-plan.md` в `docs/plans/2026-12-05-langswitcher-rust.md` (verbatim, через `write`).
- `cargo init` не обязателен; создать структуру вручную через `write`.
- `Cargo.toml`: package `lang_switcher`, `[[bin]] name = "LangSwitcher"`, edition 2024.
- Release profile: `opt-level=3`, `lto="thin"`, `codegen-units=1`, `strip=true`, `panic="abort"`.
- `.cargo/config.toml`: `target.x86_64-pc-windows-msvc.rustflags = ["-C","target-feature=+crt-static"]` (если ломает сборку — убрать и зафиксировать причину).
- `.gitignore`: `/target`, `*.pdb`, `*.log`.
- `main.rs`: `#![windows_subsystem = "windows"]`, WinMain-аналог, `CommandLineToArgvW` или `std::env::args_os`, логгер, `--version`, пустой message loop.
- `README.md`: что это, сборка, аргументы, планы.
- Git init, первый коммит.

**Приёмка:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo build --release`, `LangSwitcher.exe --version` пишет версию в лог/консоль, окна нет.

### Этап 1. Чистое ядро
**Файлы:** `src/core/lang.rs`, `layouts.rs`, `convert.rs`, `script.rs`, `src/config.rs`, тесты в модулях.

- Порт `LangOf`, `LayoutSet`, `NextLayoutFor` + все кейсы `test_logic.cpp`:
  - EN/RU/UK/DE/0;
  - RU→EN, EN→RU, UK→RU, other→RU;
  - shift→UK, EN→UK, UK→UK;
  - no UK/no RU.
- Динамическая карта: `ToUnicodeEx` для VK 0x20..=0xDF, shift 0/1, HKL; обратная карта char→(VK,shift); выбирать основной VK, не numpad.
- Dead keys: `ToUnicodeEx == -1` пропускать; fallback для известных RU/UK/EN символов.
- `convert_text`: латиница ↔ кириллица по одной и той же VK+Shift; цифры/неизвестное не менять; смешанный текст обрабатывать по символам.
- `script.rs`: считать буквы латиницы/кириллицы, определять toCyrillic/toLatin, выбирать RU/UK по текущей раскладке или наличию `і/ї/є/ґ`.
- `config.rs`: serde-структуры, дефолты, `load`, `validate`, неизвестные поля не ломают загрузку; пути `%APPDATA%`.
- Диагностика `--dump-maps`: писать в лог VK/Shift/char для EN/RU/UK (не текст пользователя).
- Unit-тесты: `GHBDTN`→`ПРИВЕТ`, `ghbdtn`→`привет`, `~@#&`→`Ё"№?`, UK `]`→`ї`, `s`→`і`, `'`→`є`, цифры без изменений, пустая строка, смешанный текст.

**Приёмка:** `cargo test` зелёный; карта сверена с реальными раскладками на машине; `cargo clippy` чистый.

### Этап 2. Хук, раскладка, индикатор, звук, инфраструктура
**Файлы:** `platform/hook.rs`, `layout_apply.rs`, `indicator/*`, `sound.rs`, `single_instance.rs`, `autostart.rs`, `monitors.rs`, `selftest.rs`, `hooktest.rs`, `app.rs`, `main.rs`.

- `SetWindowsHookExW(WH_KEYBOARD_LL)`; состояние в атомиках; callback <1 мс.
- Space down при Win: dummy 0xE8, расчёт target, `PostMessage(WM_APP_SWITCH)`; swallow down/up.
- Win up: `WM_APP_HIDE`; сброс.
- Shift+Win+Space → UK; UK→RU.
- `ApplyLayout`: PostMessage fg + focus, wParam=1; проверка `GetKeyboardLayout` 2–3 раза; fallback wParam=0; без `AttachThreadInput`.
- Индикатор: layered/topmost/toolwindow/noactivate/transparent; DPI-масштаб; позиция по foreground (конфиг cursor); GDI+ подсветка; тема/акцент; звук.
- Min visible 80 мс + fallback hide 150/2000 мс.
- Синглтон тот же `Local\LangSwitcher.SingleInstance`; автозагрузка то же значение.
- `--selftest`: без хука; окно show/hide, применение к тестовому окну, restore.
- `--hooktest`: тестовое окно, установка хука, SendInput, watchdog, restore, проверка swallow.

**Приёмка:** `--selftest` PASS; `--hooktest` PASS 2–3 раза; реальные Win+Space/Shift+Win+Space; системный индикатор не появляется; фокус не крадётся; 0% CPU.

### Этап 3. Автозамена
**Файлы:** `core/corrector.rs`, `platform/clipboard.rs`, `platform/input.rs`, `correcttest.rs`.

- Worker-поток; захват foreground/focus; отмена при смене фокуса.
- Выделение `Ctrl+Shift+Left` × N; копирование `Ctrl+Insert`; poll по sequence number; ретраи.
- Конвертация динамической картой; выбор target; `Shift+Insert`; restore буфера.
- Снимок буфера: CF_UNICODETEXT/CF_TEXT/CF_DIB/CF_BITMAP/CF_HDROP/CF_ENHMETAFILE/кастомные HGLOBAL; при неудаче — text-only + лог.
- Restore только если `GetClipboardSequenceNumber` не изменился; иначе не затирать новое.
- `--correcttest`: edit-контрол, lower/upper/символы, RU/UK, буфер с текстом/картинкой, смена фокуса.

**Приёмка:** `--correcttest` PASS 3 раза; Notepad/Chrome/Terminal вручную; буфер не теряется; UI не залипает.

### Этап 4. Доводка
**Файлы:** `config.rs`, `tray.rs`, `logging.rs`, `app.rs`, `README.md`.

- Конфиг: enabled, исключения процессов, монитор, тема, акцент, opacity, min_visible, hide_delay, коды (iso/ua), звук, дефолтная кириллица, хоткеи автозамены, лог.
- Живая тема/акцент (`WM_SETTINGCHANGE`, `WM_DWMCOLORIZATIONCOLORCHANGED`), DPI (`WM_DPICHANGED`).
- Исключения: если foreground в списке — не глотать Win+Space, не показывать индикатор.
- `--quit`, `--reload`, второй экземпляр будит первый.
- Трей опционально (по умолчанию off): Выход/Reload/Автозапуск.
- Логи: `%LOCALAPPDATA%\LangSwitcher\logs`, ротация, panic hook, без текста.
- README: сборка, конфиг, ограничения, миграция.

**Приёмка:** конфиг работает; исключения проходят; тема/DPI живые; `--install/--uninstall`; синглтон; трей off по умолчанию.

### Этап 5. Приёмка и релиз
- Остановить старый C++ процесс, снять его автозагрузку, поставить новый путь, запустить.
- Финальный независимый прогон тестера, `dist/LangSwitcher.exe`, коммит.
- Проверить после логина/перезагрузки, что старый не висит, новый работает.

## 5. Тест-план

Команды:

```
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
.\target\release\LangSwitcher.exe --selftest
.\target\release\LangSwitcher.exe --hooktest
.\target\release\LangSwitcher.exe --correcttest
```

- Unit: логика, конфиг, конвертация на моках, script, хоткеи, исключения.
- Integration: selftest/hooktest/correcttest, 3 прогона.
- Manual: Notepad, Chrome/Edge, Telegram, VS Code, Windows Terminal, Explorer, Win+R, Task Manager (elevated — ожидаемое ограничение), CS2/BeamNG borderless/fullscreen, 2 монитора, 100/125/150%, тема/акцент, автозапуск, синглтон, звук.
- Перед integration: остановить старый `LangSwitcher.exe`, проверить `ShellExperienceHost`, сохранить раскладку/буфер, после — восстановить.
- Тестер не правит код; scratch-скрипты в `C:\Users\larik\AppData\Local\Temp\opencode`.
- Честно указывать, сколько файлов/тестов/строк реально проверено.

## 6. Риски

- Elevated/UIPI: SendInput/PostMessage блокируются; Task Manager/elevated-игры могут не работать. Как в C++; принять или позже elevated-режим.
- Античиты: LL-хук могут блокировать; исключения по процессу.
- Exclusive fullscreen: индикатор может не появиться; borderless лучше.
- UWP/CoreWindow: не достучаться (как в C++).
- Другие раскладки: классический режим EN/RU/UK; P2 all-layouts.
- Dead keys: динамическая карта пропускает; fallback.
- Буфер: best-effort snapshot; текст не терять.
- Win10: DWM rounded corners нет — fallback.
- Старый процесс с хуком: остановить перед integration, иначе два хука.

## 7. Дефолты

- Индикатор — монитор активного окна (`monitor = "foreground"`), конфиг может вернуть `cursor`.
- Украинский — `UA` (конфиг `iso` вернёт `UK`).
- Трей — off.
- `Pause` = 1 слово, `ScrollLock` = 10; дефолтная кириллица RU, если установлена; текущая UK → UK.
- Конфиг `%APPDATA%\LangSwitcher\config.toml`; логи `%LOCALAPPDATA%\LangSwitcher\logs`.
- Синглтон/автозагрузка — те же имена, что в C++.
- Готовый exe — `dist/LangSwitcher.exe`.

## 8. Рабочие договорённости для сабов

- Кодер: пишет код и unit-тесты, не трогает старый C++ проект, не запускает invasive integration-тесты без оркестратора, коммитит этап, отчитывается файлами/командами/выводом.
- Тестер: не правит код проекта, независимо читает diff, гоняет проверки, пишет scratch в temp, отчитывается точными командами/выводом; баги — оркестратору, не «молча исправил».
- Оркестратор: принимает этап, передаёт баг кодеру в его сессию, тестеру — на перепроверку. Новых сабов на каждый этап не создавать.
- Бюджетные модели, без дорогих.
- Файловые правила: `write`/`edit` для текста, PowerShell только сборка/тесты/файловые операции.
