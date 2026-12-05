# LangSwitcher (Rust)

Переписывание C++-версии LangSwitcher на Rust: глобальный `Win+Space` для
переключения раскладки, индикатор выбора языка, автозамена слова по `Pause` /
`ScrollLock`, автозагрузка и синглтон. Без GUI-фреймворков — только Win32 и GDI+.

Полный план: [docs/plans/2026-12-05-langswitcher-rust.md](docs/plans/2026-12-05-langswitcher-rust.md).

## Статус

- Этап 0: каркас, CLI, файловый логгер, пустой message loop.
- Этап 1: чистое ядро — раскладки, динамическая карта конвертации, конфиг TOML.
- Этапы 2–5 (хук, индикатор, автозамена, приёмка) — впереди.

Сейчас работает `--version` / `--help`; переключение раскладки подключается на
Этапе 2.

## Сборка

Требования: Rust 1.97.1 MSVC, Windows 11 x64. Static CRT включён через
`.cargo/config.toml`.

```powershell
cargo build --release
```

Готовый бинарник: `target\release\LangSwitcher.exe`.

## Аргументы

```text
LangSwitcher              запустить в фоне
LangSwitcher --version    показать версию
LangSwitcher --help       показать справку
```

Логи: `%LOCALAPPDATA%\LangSwitcher\logs\LangSwitcher.log`.

## Проверки

```powershell
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
```

## Структура

```text
src/
  main.rs       — точка входа, message loop
  cli.rs        — аргументы и консольный вывод
  logging.rs    — файловый логгер
docs/plans/     — план переписывания
assets/         — ресурсы (click.wav)
```
