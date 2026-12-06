# LangSwitcher (Rust)

Быстрый переключатель раскладки клавиатуры для Windows 10/11 и автокорректор текста, набранного в неправильной раскладке. Переписан с C++ (`Lariksgfd/LangSwitcher`) на Rust + чистый Win32 / GDI+ (0% CPU в простое, без сторонних GUI-фреймворков).

## Возможности

- **Перехват `Win+Space` и `Shift+Win+Space`:** переключение `RU ↔ EN` (из `UA` или другой раскладки → `RU`) и `Shift+Win+Space` → `UA` с полным подавлением системного оверлея Windows; при удержании `Win` повторный `Space` листает раскладки по кругу.
- **Компактный индикатор:** минималистичная карточка шириной `140 px` (при 100% DPI), нативные скруглённые углы и бордер `DWMWA_BORDER_COLOR` в Windows 11, живая поддержка светлой/тёмной темы и DPI, нейтральная графитовая палитра по умолчанию с возможностью задать свой `#RRGGBB` акцент.
- **Звук щелчка:** встроенный `click.wav` воспроизводится из памяти с программной регулировкой громкости (`0..100`).
- **Автозамена текста:** `Pause` — последнее слово, `ScrollLock` — до 10 слов (`words_long` настраивается до 200); динамические карты клавиш через `ToUnicodeEx` (без смещения регистра и спецсимволов), отмена при смене фокуса, сохранение форматов буфера обмена (картинки, файлы, текст) и маркеры исключения от засорения истории `Win+V`.
- **Инфраструктура:** исключения по процессам (`excluded_processes` с масками `*` и `?`), синглтон, опциональная иконка в системном трее, ротация логов с panic hook.

## Установка и запуск

1. Скачайте готовый `LangSwitcher.exe` из **GitHub Releases** или соберите из исходников:
   - Требования: Rust `1.97+` (MSVC) и Windows 10/11 x64 (`static CRT` уже включён в `.cargo/config.toml`).
   - Сборка:
     ```powershell
     cargo build --release
     ```
   - Исполняемый файл появится в `target\release\LangSwitcher.exe`.
2. Обычный запуск в фоне — просто откройте `LangSwitcher.exe`.
3. Добавить или убрать из автозагрузки (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`):
   ```powershell
   .\LangSwitcher.exe --install
   .\LangSwitcher.exe --uninstall
   ```

## CLI-аргументы

```text
LangSwitcher.exe                      запустить в фоне
LangSwitcher.exe --version            показать версию
LangSwitcher.exe --help               показать справку
LangSwitcher.exe --quit               остановить работающий экземпляр
LangSwitcher.exe --reload             перечитать конфиг
LangSwitcher.exe --install            добавить в автозагрузку HKCU\Run
LangSwitcher.exe --uninstall          убрать из автозагрузки
LangSwitcher.exe --dump-maps          выгрузить карты раскладок в лог
LangSwitcher.exe --selftest           проверить индикатор и раскладки без хука
LangSwitcher.exe --hooktest           интеграционный тест хука (видимое окно)
LangSwitcher.exe --hooktest --passive тихий тест хука без окна, фокуса и смены раскладки
LangSwitcher.exe --correcttest        тест автозамены с edit-контролом и буфером обмена
```

> **Примечание для PowerShell:** так как `LangSwitcher.exe` собран с `windows_subsystem = "windows"`, для вывода консольных сообщений диагностические команды удобно запускать через `| Out-String`, например `.\LangSwitcher.exe --version | Out-String`.

## Конфигурация и логи

- **Конфиг:** `%APPDATA%\LangSwitcher\config.toml` — загружается при старте и по `--reload`. Отсутствующие поля берут значения по умолчанию, неизвестные игнорируются, числовые значения клампятся в безопасные пределы.
- **Логи:** `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log` (ротация по размеру). В лог пишутся только служебные события, длины и коды ошибок — текст, который печатает пользователь, никогда не логируется.

Полный пример `config.toml` со значениями по умолчанию:

```toml
enabled = true
# Базовое имя exe без пути и без учёта регистра; поддерживаются маски `*` и `?`
excluded_processes = ["taskmgr.exe", "game*.exe"]

[indicator]
monitor = "foreground"   # foreground | cursor
theme = "auto"           # auto | light | dark
accent = ""              # "" = нейтральная графитовая палитра, либо "#RRGGBB"
opacity = 245            # 30..255
min_visible_ms = 80      # 0..5000
hide_delay_ms = 150      # 0..5000
language_code = "ua"     # ua | uk | iso (iso = UK)
sound = true
volume = 100             # 0..100

[corrector]
enabled = true
default_cyrillic = "ru"  # ru | uk | ua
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
enabled = false          # иконка в системном трее

[logging]
level = "info"           # error | warn | info | debug | trace
max_bytes = 1048576      # 64 КиБ .. 128 МиБ
max_files = 3            # всего файлов, включая активный
```

## Ограничения

- **UIPI / elevated-окна:** процессы с правами администратора (например, Task Manager) блокируют `PostMessage` и `SendInput` от обычного процесса.
- **Exclusive fullscreen:** в полноэкранных играх с монопольным захватом экрана индикатор может не отображаться (в borderless-режиме работает штатно).
- **Античиты:** некоторые античиты блокируют глобальный `WH_KEYBOARD_LL` — добавляйте такие игры в `excluded_processes`.

## Лицензия

MIT
