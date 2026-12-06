//! Звук клика из встроенного `assets/click.wav`.
//!
//! WAV включается в exe через `include_bytes!` и играется через
//! `PlaySoundW(SND_MEMORY | SND_ASYNC)`. Громкость `PlaySoundW` не умеет,
//! поэтому PCM масштабируется программно и кэшируется по проценту.
//! Буфер живёт весь процесс — временный файл не нужен.

use std::sync::Mutex;

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

static CLICK_WAV: &[u8] = include_bytes!("../../assets/click.wav");

/// Кэш масштабированных буферов по проценту громкости.
static SCALED: Mutex<Vec<(u8, &'static [u8])>> = Mutex::new(Vec::new());

/// Проигрывает клик асинхронно. Ошибка не критична для переключения.
pub fn play_click(volume: u8) {
    let volume = volume.min(100);
    let bytes = if volume == 100 {
        CLICK_WAV
    } else {
        scaled_wav(volume).unwrap_or(CLICK_WAV)
    };
    if bytes.len() < 44 {
        log::warn!("click.wav повреждён: {} байт", bytes.len());
        return;
    }

    let played = unsafe {
        PlaySoundW(
            PCWSTR(bytes.as_ptr().cast()),
            None,
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
    if played.0 == 0 {
        log::warn!("не удалось воспроизвести click.wav");
    }
}

/// Возвращает масштабированный WAV из кэша; буфер утекает намеренно, потому
/// что `PlaySoundW(SND_ASYNC)` читает память после возврата из функции.
fn scaled_wav(volume: u8) -> Option<&'static [u8]> {
    let mut guard = match SCALED.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(&(_, bytes)) = guard
        .iter()
        .find(|&&(cached_volume, _)| cached_volume == volume)
    {
        return Some(bytes);
    }

    let scaled = apply_gain(CLICK_WAV, volume)?;
    let leaked: &'static [u8] = Box::leak(scaled.into_boxed_slice());
    guard.push((volume, leaked));
    Some(leaked)
}

/// Масштабирует 16-bit PCM в WAV, не меняя заголовок.
///
/// `None` — файл не RIFF/WAVE, не PCM 16-bit или повреждён.
pub fn apply_gain(wav: &[u8], percent: u8) -> Option<Vec<u8>> {
    if wav.len() < 44 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }

    let mut offset = 12usize;
    let mut format_tag = 0u16;
    let mut bits_per_sample = 0u16;
    let mut data_range: Option<(usize, usize)> = None;

    while offset + 8 <= wav.len() {
        let id = &wav[offset..offset + 4];
        let size = u32::from_le_bytes([
            wav[offset + 4],
            wav[offset + 5],
            wav[offset + 6],
            wav[offset + 7],
        ]) as usize;
        let body = offset + 8;
        let end = body.checked_add(size)?;
        if end > wav.len() {
            break;
        }

        if id == b"fmt " && size >= 16 {
            format_tag = u16::from_le_bytes([wav[body], wav[body + 1]]);
            bits_per_sample = u16::from_le_bytes([wav[body + 14], wav[body + 15]]);
        } else if id == b"data" {
            data_range = Some((body, end));
            break;
        }

        offset = end + (size & 1);
    }

    if format_tag != 1 || bits_per_sample != 16 {
        return None;
    }
    let (start, end) = data_range?;
    if (end - start) % 2 != 0 {
        return None;
    }

    let mut scaled = wav.to_vec();
    let gain = i32::from(percent.min(100));
    for sample in scaled[start..end].chunks_exact_mut(2) {
        let value = i16::from_le_bytes([sample[0], sample[1]]);
        let adjusted =
            (i32::from(value) * gain / 100).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
        let bytes = (adjusted as i16).to_le_bytes();
        sample[0] = bytes[0];
        sample[1] = bytes[1];
    }
    Some(scaled)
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

    #[test]
    fn gain_scales_pcm_samples() {
        let half = apply_gain(CLICK_WAV, 50).unwrap();
        let original_sample = i16::from_le_bytes([CLICK_WAV[44], CLICK_WAV[45]]);
        let half_sample = i16::from_le_bytes([half[44], half[45]]);
        assert_eq!(half_sample, original_sample / 2);

        let muted = apply_gain(CLICK_WAV, 0).unwrap();
        assert!(
            muted[44..].chunks_exact(2).all(|sample| sample == [0, 0]),
            "нулевая громкость должна давать тишину"
        );

        let full = apply_gain(CLICK_WAV, 100).unwrap();
        assert_eq!(full, CLICK_WAV);
        assert_eq!(&full[..44], &CLICK_WAV[..44]);
    }

    #[test]
    fn gain_rejects_non_pcm_or_truncated() {
        assert!(apply_gain(b"", 50).is_none());
        assert!(apply_gain(&[0u8; 16], 50).is_none());

        let mut broken = CLICK_WAV.to_vec();
        broken[0] = b'X';
        assert!(apply_gain(&broken, 50).is_none());

        let truncated = &CLICK_WAV[..CLICK_WAV.len() - 1];
        assert!(apply_gain(truncated, 50).is_none());
    }

    #[test]
    fn gain_clamps_extreme_values() {
        let boosted = apply_gain(CLICK_WAV, 100).unwrap();
        assert_eq!(boosted, CLICK_WAV);
        let clamped = apply_gain(CLICK_WAV, 255).unwrap();
        assert_eq!(clamped, CLICK_WAV);
    }
}
