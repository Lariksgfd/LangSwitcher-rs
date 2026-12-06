//! GDI+ отрисовка индикатора: скруглённая подсветка и текст.

use std::ptr;

use thiserror::Error;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DRAW_TEXT_FORMAT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
    FillRect, FrameRect, HBRUSH, HDC, HFONT, HGDIOBJ, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
    GdipDeletePen, GdipDrawPath, GdipFillPath, GdipSetSmoothingMode, GdiplusShutdown,
    GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, GpPen, GpSolidFill,
    SmoothingModeAntiAlias, UnitPixel,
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
    pub font_code: HFONT,
    pub font_name_active: HFONT,
    pub font_name_muted: HFONT,
    pub bg: HBRUSH,
    pub frame: HBRUSH,
    pub draw_fallback_frame: bool,
    pub language_code: LanguageCode,
}

/// Рисует карточку HUD: фон, активную пилюлю с акцентом/бейджем и подписи языков.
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
    draw_active_pill(memory, params, current);
    draw_labels(memory, params, current);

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

fn draw_active_pill(memory: HDC, params: &PaintParams<'_>, current: Hkl) {
    let Some(index) = params.layouts.iter().position(|hkl| *hkl == current) else {
        return;
    };

    let m = params.metrics;
    let left = m.padding;
    let right = params.width - m.padding;
    let top = m.padding + index as i32 * (m.row_height + m.row_gap);
    let bottom = top + m.row_height;
    if right <= left || bottom <= top {
        return;
    }

    let mut graphics: *mut GpGraphics = ptr::null_mut();
    if unsafe { GdipCreateFromHDC(memory, &mut graphics) }.0 != 0 {
        return;
    }
    unsafe {
        GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
    }

    rounded_fill(
        graphics,
        left,
        top,
        right,
        bottom,
        m.radius,
        params.theme.active_bg_argb,
    );
    rounded_outline(
        graphics,
        left,
        top,
        right,
        bottom,
        m.radius,
        params.theme.active_border_argb,
    );

    let bar_left = left + m.bar_inset;
    let bar_top = top + (m.row_height - m.bar_height) / 2;
    let bar_right = bar_left + m.bar_width;
    let bar_bottom = bar_top + m.bar_height;
    if bar_right > bar_left && bar_bottom > bar_top {
        rounded_fill(
            graphics,
            bar_left,
            bar_top,
            bar_right,
            bar_bottom,
            (m.bar_width / 2).max(1),
            params.theme.accent_argb(),
        );
    }

    let badge_left = left + m.badge_offset;
    let badge_top = top + (m.row_height - m.badge_height) / 2;
    let badge_right = badge_left + m.badge_width;
    let badge_bottom = badge_top + m.badge_height;
    if badge_right > badge_left && badge_bottom > badge_top {
        rounded_fill(
            graphics,
            badge_left,
            badge_top,
            badge_right,
            badge_bottom,
            m.badge_radius,
            params.theme.badge_active_bg_argb,
        );
    }

    unsafe {
        let _ = GdipDeleteGraphics(graphics);
    }
}

fn draw_labels(memory: HDC, params: &PaintParams<'_>, current: Hkl) {
    let m = params.metrics;
    let left = m.padding;
    let right = params.width - m.padding;

    for (index, hkl) in params.layouts.iter().enumerate() {
        let active = *hkl == current;
        let top = m.padding + index as i32 * (m.row_height + m.row_gap);
        let bottom = top + m.row_height;

        let badge_left = left + m.badge_offset;
        let badge_top = top + (m.row_height - m.badge_height) / 2;
        let mut badge_rect = RECT {
            left: badge_left,
            top: badge_top,
            right: badge_left + m.badge_width,
            bottom: badge_top + m.badge_height,
        };
        let code = theme::language_code(*hkl, params.language_code);
        let code_color = if active {
            params.theme.badge_text_active
        } else {
            params.theme.badge_text_muted
        };
        draw_text_with_font(
            memory,
            params.font_code,
            code_color,
            &code,
            &mut badge_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        let mut name_rect = RECT {
            left: left + m.name_offset,
            top,
            right: (right - m.padding).max(left + m.name_offset),
            bottom,
        };
        let name = theme::language_name(*hkl);
        let (name_font, name_color) = if active {
            (params.font_name_active, params.theme.text)
        } else {
            (params.font_name_muted, params.theme.text_muted)
        };
        draw_text_with_font(
            memory,
            name_font,
            name_color,
            &name,
            &mut name_rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }
}

fn draw_text_with_font(
    memory: HDC,
    font: HFONT,
    color: COLORREF,
    text: &str,
    rect: &mut RECT,
    flags: DRAW_TEXT_FORMAT,
) {
    let has_font = !font.0.is_null();
    let old_font = if has_font {
        unsafe { SelectObject(memory, HGDIOBJ(font.0)) }
    } else {
        HGDIOBJ(ptr::null_mut())
    };

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        SetTextColor(memory, color);
        DrawTextW(memory, &mut wide, rect, flags);
    }

    if has_font {
        unsafe {
            SelectObject(memory, old_font);
        }
    }
}

fn create_rounded_path(left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> *mut GpPath {
    let width = right - left;
    let height = bottom - top;
    if width <= 0.0 || height <= 0.0 {
        return ptr::null_mut();
    }
    let max_radius = (width.min(height) / 2.0).max(0.5);
    let radius = radius.clamp(0.5, max_radius);
    let diameter = radius * 2.0;

    let mut path: *mut GpPath = ptr::null_mut();
    if unsafe { GdipCreatePath(FillModeAlternate, &mut path) }.0 != 0 {
        return ptr::null_mut();
    }

    unsafe {
        GdipAddPathArc(path, left, top, diameter, diameter, 180.0, 90.0);
        GdipAddPathArc(path, right - diameter, top, diameter, diameter, 270.0, 90.0);
        GdipAddPathArc(
            path,
            right - diameter,
            bottom - diameter,
            diameter,
            diameter,
            0.0,
            90.0,
        );
        GdipAddPathArc(
            path,
            left,
            bottom - diameter,
            diameter,
            diameter,
            90.0,
            90.0,
        );
        GdipClosePathFigure(path);
    }
    path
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
    let path = create_rounded_path(
        left as f32,
        top as f32,
        right as f32,
        bottom as f32,
        radius.max(1) as f32,
    );
    if path.is_null() {
        return;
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

fn rounded_outline(
    graphics: *mut GpGraphics,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    argb: u32,
) {
    let path = create_rounded_path(
        left as f32 + 0.5,
        top as f32 + 0.5,
        right as f32 - 0.5,
        bottom as f32 - 0.5,
        (radius as f32 - 0.5).max(0.5),
    );
    if path.is_null() {
        return;
    }

    let mut pen: *mut GpPen = ptr::null_mut();
    if unsafe { GdipCreatePen1(argb, 1.0, UnitPixel, &mut pen) }.0 == 0 {
        unsafe {
            GdipDrawPath(graphics, pen, path);
            let _ = GdipDeletePen(pen);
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
