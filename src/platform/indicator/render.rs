//! GDI+ отрисовка индикатора: скруглённая подсветка и текст.

use std::ptr;

use thiserror::Error;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, FillRect, FrameRect, HBRUSH, HDC, HFONT, HGDIOBJ, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipFillPath,
    GdipSetSmoothingMode, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush,
    GpGraphics, GpPath, GpSolidFill, SmoothingModeAntiAlias,
};

use crate::config::LanguageCode;
use crate::core::lang::Hkl;
use crate::platform::layout_apply::foreground_layout;

use super::Metrics;
use super::theme::{self, Theme};

/// GDI+ живёт всё время работы приложения; `Drop` освобождает токен.
pub struct GdiPlus {
    token: usize,
}

impl GdiPlus {
    /// Инициализирует GDI+ один раз для процесса.
    pub fn new() -> Result<Self, GdiPlusError> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: false.into(),
            SuppressExternalCodecs: false.into(),
        };
        let mut token = 0usize;
        let status = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
        if status.0 != 0 {
            return Err(GdiPlusError::Status(status.0));
        }
        Ok(Self { token })
    }
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.token) };
    }
}

/// Ошибка инициализации GDI+.
#[derive(Debug, Error)]
pub enum GdiPlusError {
    #[error("GDI+ не инициализировался: status {0}")]
    Status(i32),
}

/// Параметры кадра отрисовки.
pub struct PaintParams<'a> {
    pub width: i32,
    pub height: i32,
    pub layouts: &'a [Hkl],
    pub highlight: Hkl,
    pub theme: &'a Theme,
    pub metrics: &'a Metrics,
    pub font: HFONT,
    pub bg: HBRUSH,
    pub frame: HBRUSH,
    pub draw_fallback_frame: bool,
    pub language_code: LanguageCode,
}

/// Рисует фон, опциональную fallback-рамку, акцентную плашку и коды языков в memory DC.
pub fn paint(hdc: HDC, params: &PaintParams<'_>) {
    if params.width <= 0 || params.height <= 0 {
        return;
    }

    let memory = unsafe { CreateCompatibleDC(Some(hdc)) };
    if memory.0.is_null() {
        return;
    }
    let bitmap = unsafe { CreateCompatibleBitmap(hdc, params.width, params.height) };
    if bitmap.0.is_null() {
        unsafe {
            let _ = DeleteDC(memory);
        }
        return;
    }

    let old_bitmap = unsafe { SelectObject(memory, HGDIOBJ(bitmap.0)) };
    let rect = RECT {
        left: 0,
        top: 0,
        right: params.width,
        bottom: params.height,
    };

    unsafe {
        FillRect(memory, &rect, params.bg);
        if params.draw_fallback_frame {
            FrameRect(memory, &rect, params.frame);
        }
        SetBkMode(memory, TRANSPARENT);
    }

    let current = if params.highlight.is_none() {
        foreground_layout()
    } else {
        params.highlight
    };
    draw_highlights(memory, params, current);
    draw_codes(memory, params, current);

    unsafe {
        let _ = BitBlt(
            hdc,
            0,
            0,
            params.width,
            params.height,
            Some(memory),
            0,
            0,
            SRCCOPY,
        );
        SelectObject(memory, old_bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory);
    }
}

fn draw_highlights(memory: HDC, params: &PaintParams<'_>, current: Hkl) {
    let mut graphics: *mut GpGraphics = ptr::null_mut();
    if unsafe { GdipCreateFromHDC(memory, &mut graphics) }.0 != 0 {
        return;
    }
    unsafe {
        GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
    }

    for (index, hkl) in params.layouts.iter().enumerate() {
        if *hkl != current {
            continue;
        }
        let top = params.metrics.padding + index as i32 * params.metrics.row_height;
        let bottom = top + params.metrics.row_height;
        let left = params.metrics.padding;
        let right = params.width - params.metrics.padding;
        if right > left && bottom > top {
            rounded_fill(
                graphics,
                left,
                top,
                right,
                bottom,
                params.metrics.radius,
                params.theme.accent_argb(),
            );
        }
    }

    unsafe {
        let _ = GdipDeleteGraphics(graphics);
    }
}

fn draw_codes(memory: HDC, params: &PaintParams<'_>, current: Hkl) {
    let has_font = !params.font.0.is_null();
    let old_font = if has_font {
        unsafe { SelectObject(memory, HGDIOBJ(params.font.0)) }
    } else {
        HGDIOBJ(ptr::null_mut())
    };

    for (index, hkl) in params.layouts.iter().enumerate() {
        let top = params.metrics.padding + index as i32 * params.metrics.row_height;
        let mut row = RECT {
            left: params.metrics.padding,
            top,
            right: params.width - params.metrics.padding,
            bottom: top + params.metrics.row_height,
        };
        let mut label: Vec<u16> = theme::language_code(*hkl, params.language_code)
            .encode_utf16()
            .collect();
        let color = if *hkl == current {
            params.theme.active_text
        } else {
            params.theme.text
        };
        unsafe {
            SetTextColor(memory, color);
            DrawTextW(
                memory,
                &mut label,
                &mut row,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }

    if has_font {
        unsafe {
            SelectObject(memory, old_font);
        }
    }
}

fn rounded_fill(
    graphics: *mut GpGraphics,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    argb: u32,
) {
    let max_radius = ((right - left).min(bottom - top) / 2).max(1);
    let radius = radius.clamp(1, max_radius);
    let diameter = (radius * 2) as f32;
    let left_f = left as f32;
    let top_f = top as f32;
    let right_f = right as f32;
    let bottom_f = bottom as f32;

    let mut path: *mut GpPath = ptr::null_mut();
    if unsafe { GdipCreatePath(FillModeAlternate, &mut path) }.0 != 0 {
        return;
    }

    unsafe {
        GdipAddPathArc(path, left_f, top_f, diameter, diameter, 180.0, 90.0);
        GdipAddPathArc(
            path,
            right_f - diameter,
            top_f,
            diameter,
            diameter,
            270.0,
            90.0,
        );
        GdipAddPathArc(
            path,
            right_f - diameter,
            bottom_f - diameter,
            diameter,
            diameter,
            0.0,
            90.0,
        );
        GdipAddPathArc(
            path,
            left_f,
            bottom_f - diameter,
            diameter,
            diameter,
            90.0,
            90.0,
        );
        GdipClosePathFigure(path);
    }

    let mut brush: *mut GpSolidFill = ptr::null_mut();
    if unsafe { GdipCreateSolidFill(argb, &mut brush) }.0 == 0 {
        unsafe {
            GdipFillPath(graphics, brush.cast::<GpBrush>(), path);
            let _ = GdipDeleteBrush(brush.cast::<GpBrush>());
        }
    }
    unsafe {
        let _ = GdipDeletePath(path);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rounded_radius_is_clamped_inside_row() {
        // Проверка чистой арифметики, без вызова GDI+.
        let radius = 40;
        let row_height = 28;
        let max_radius = (140_i32.min(row_height) / 2).max(1);
        assert_eq!(radius.clamp(1, max_radius), 14);
    }
}
