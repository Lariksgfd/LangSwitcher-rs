//! Звук клика из встроенного `assets/click.wav`.
//!
//! WAV включается в exe через `include_bytes!` и играется через
//! `PlaySoundW(SND_MEMORY | SND_ASYNC)`. Буфер статический, поэтому живёт
//! весь процесс — временный файл не нужен и на диск ничего не пишется.

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

static CLICK_WAV: &[u8] = include_bytes!("../../assets/click.wav");

/// Проигрывает клик асинхронно. Ошибка не критична для переключения.
pub fn play_click() {
    if CLICK_WAV.len() < 44 {
        log::warn!("click.wav повреждён: {} байт", CLICK_WAV.len());
        return;
    }

    let played = unsafe {
        PlaySoundW(
            PCWSTR(CLICK_WAV.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if played.0 == 0 {
        log::warn!("не удалось воспроизвести click.wav");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_wav_has_riff_header() {
        assert!(CLICK_WAV.len() > 44);
        assert_eq!(&CLICK_WAV[..4], b"RIFF");
        assert_eq!(&CLICK_WAV[8..12], b"WAVE");
    }
}
