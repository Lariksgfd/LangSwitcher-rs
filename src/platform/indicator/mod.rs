//! Всплывающий индикатор раскладки: неактивируемое layered-окно.

pub mod render;
pub mod theme;

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::time::Instant;

use thiserror::Error;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject, EndPaint, FW_MEDIUM, HBRUSH, HFONT, HGDIOBJ,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IsWindowVisible, KillTimer,
    LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST,
    WM_PAINT, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::config::{Config, IndicatorConfig};
use crate::core::lang::Hkl;
use crate::core::layouts::collect_all_layouts;
use crate::platform::{hook, monitors};

use self::render::PaintParams;
use self::theme::Theme;

const INDICATOR_CLASS: PCWSTR = w!("LangSwitcherIndicator");
const INDICATOR_TITLE: PCWSTR = w!("LangSwitcher");
const TIMER_HIDE: usize = 1;
const TIMER_FALLBACK_HIDE: usize = 2;
const FALLBACK_HIDE_MS: u32 = 2000;
const BASE_WIDTH: f64 = 140.0;
const BASE_ROW: f64 = 28.0;
const BASE_PADDING: f64 = 8.0;
const BASE_RADIUS: f64 = 6.0;
const BASE_FONT: f64 = 15.0;

/// Обычное скрытие: не раньше `min_visible_ms`, даже если `hide_delay_ms` меньше.
fn normal_hide_delay(config: &IndicatorConfig) -> u32 {
    config
        .hide_delay_ms_u32()
        .clamp(50, 5000)
        .max(config.min_visible_ms_u32())
}

/// Страховочное скрытие: 2000 мс, но не раньше `min_visible_ms`.
fn fallback_hide_delay(config: &IndicatorConfig) -> u32 {
    FALLBACK_HIDE_MS.max(config.min_visible_ms_u32())
}

/// Метрики окна в физических пикселях с учётом DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    pub width: i32,
    pub height: i32,
    pub padding: i32,
    pub row_height: i32,
    pub radius: i32,
    pub font_height: i32,
}

impl Metrics {
    /// Считает размеры для `count` строк при масштабе `scale` (1.0 = 96 DPI).
    pub fn for_layouts(count: usize, scale: f64) -> Self {
        let scale = scale.clamp(0.5, 4.0);
        let padding = (BASE_PADDING * scale).round() as i32;
        let row_height = (BASE_ROW * scale).round() as i32;
        let rows = count.max(1) as i32;
        Self {
            width: (BASE_WIDTH * scale).round() as i32,
            height: padding * 2 + row_height * rows,
            padding,
            row_height,
            radius: (BASE_RADIUS * scale).round().max(1.0) as i32,
            font_height: -((BASE_FONT * scale).round() as i32),
        }
    }
}

struct Placement {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

struct ShowPlan {
    placement: Placement,
    border_color: COLORREF,
    opacity: u8,
    fallback_ms: u32,
    hide_ms: Option<u32>,
}

struct RefreshPlan {
    border_color: COLORREF,
    placement: Option<Placement>,
}

enum HideAction {
    None,
    Delay(u32),
    HideNow,
}

struct IndicatorState {
    config: IndicatorConfig,
    layouts: Vec<Hkl>,
    highlight: Hkl,
    visible: bool,
    shown_at: Instant,
    has_dwm_border: bool,
    theme: Theme,
    metrics: Metrics,
    bg: HBRUSH,
    frame: HBRUSH,
    font: HFONT,
}

impl IndicatorState {
    fn new(config: &Config) -> Self {
        let indicator = config.indicator.clone();
        Self {
            theme: Theme::load(indicator.theme, &indicator.accent),
            config: indicator,
            layouts: Vec::new(),
            highlight: Hkl::NONE,
            visible: false,
            shown_at: Instant::now(),
            has_dwm_border: false,
            metrics: Metrics::for_layouts(1, 1.0),
            bg: HBRUSH(ptr::null_mut()),
            frame: HBRUSH(ptr::null_mut()),
            font: HFONT(ptr::null_mut()),
        }
    }

    fn prepare_show(&mut self, highlight: Hkl) -> Option<ShowPlan> {
        self.layouts = collect_all_layouts();
        if self.layouts.is_empty() {
            log::warn!("индикатор: не найдено ни одной раскладки");
            return None;
        }

        self.highlight = highlight;
        self.refresh_resources();
        self.visible = true;
        self.shown_at = Instant::now();

        Some(ShowPlan {
            placement: self.placement(),
            border_color: self.theme.frame,
            opacity: self.config.opacity_u8(),
            fallback_ms: fallback_hide_delay(&self.config),
            hide_ms: (!hook::win_down()).then(|| normal_hide_delay(&self.config)),
        })
    }

    fn prepare_hide(&mut self) -> HideAction {
        if !self.visible {
            return HideAction::None;
        }

        let elapsed = self.shown_at.elapsed().as_millis() as u32;
        let min_visible_ms = self.config.min_visible_ms_u32();
        if elapsed < min_visible_ms {
            HideAction::Delay((min_visible_ms - elapsed).max(1))
        } else {
            self.visible = false;
            self.highlight = Hkl::NONE;
            HideAction::HideNow
        }
    }

    fn prepare_hide_now(&mut self) {
        self.visible = false;
        self.highlight = Hkl::NONE;
    }

    fn prepare_refresh(&mut self) -> Option<RefreshPlan> {
        if self.layouts.is_empty() {
            return None;
        }
        self.refresh_resources();
        Some(RefreshPlan {
            border_color: self.theme.frame,
            placement: self.visible.then(|| self.placement()),
        })
    }

    fn paint(&self, hwnd: HWND, hdc: windows::Win32::Graphics::Gdi::HDC) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
            return;
        }
        let params = PaintParams {
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
            layouts: &self.layouts,
            highlight: self.highlight,
            theme: &self.theme,
            metrics: &self.metrics,
            font: self.font,
            bg: self.bg,
            frame: self.frame,
            draw_fallback_frame: !self.has_dwm_border,
            language_code: self.config.language_code,
        };
        render::paint(hdc, &params);
    }

    fn refresh_resources(&mut self) {
        let area = monitors::area(self.config.monitor);
        self.metrics = Metrics::for_layouts(self.layouts.len(), area.scale);
        self.theme = Theme::load(self.config.theme, &self.config.accent);
        self.delete_gdi();

        self.bg = unsafe { CreateSolidBrush(self.theme.bg) };
        self.frame = unsafe { CreateSolidBrush(self.theme.frame) };
        self.font = unsafe {
            CreateFontW(
                self.metrics.font_height,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                u32::from(DEFAULT_PITCH.0),
                w!("Segoe UI"),
            )
        };
        if self.font.0.is_null() {
            log::warn!("индикатор: не удалось создать шрифт Segoe UI");
        }
    }

    fn placement(&self) -> Placement {
        let area = monitors::area(self.config.monitor);
        let (x, y) = monitors::center(&area, self.metrics.width, self.metrics.height);
        Placement {
            x,
            y,
            width: self.metrics.width,
            height: self.metrics.height,
        }
    }

    fn delete_gdi(&mut self) {
        if !self.bg.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.bg.0));
            }
            self.bg = HBRUSH(ptr::null_mut());
        }
        if !self.frame.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.frame.0));
            }
            self.frame = HBRUSH(ptr::null_mut());
        }
        if !self.font.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            self.font = HFONT(ptr::null_mut());
        }
    }
}

impl Drop for IndicatorState {
    fn drop(&mut self) {
        self.delete_gdi();
    }
}

fn apply_dwm_border(hwnd: HWND, color: COLORREF) -> bool {
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &color as *const COLORREF as *const c_void,
            std::mem::size_of::<COLORREF>() as u32,
        )
    };
    if let Err(ref error) = result {
        log::debug!("индикатор: DWMWA_BORDER_COLOR недоступен: {error}");
    }
    result.is_ok()
}

fn apply_placement(hwnd: HWND, placement: Placement) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            placement.x,
            placement.y,
            placement.width,
            placement.height,
            SWP_NOACTIVATE,
        );
    }
}

fn apply_refresh(hwnd: HWND, plan: RefreshPlan) {
    apply_dwm_border(hwnd, plan.border_color);
    if let Some(placement) = plan.placement {
        apply_placement(hwnd, placement);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
        }
    }
}

fn execute_hide_action(hwnd: HWND, action: HideAction) {
    match action {
        HideAction::None => {}
        HideAction::Delay(remaining) => unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_HIDE);
            let _ = SetTimer(Some(hwnd), TIMER_HIDE, remaining, None);
        },
        HideAction::HideNow => execute_hide_now(hwnd),
    }
}

fn execute_hide_now(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_HIDE);
        let _ = KillTimer(Some(hwnd), TIMER_FALLBACK_HIDE);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Окно индикатора; живёт в UI-потоке.
pub struct Indicator {
    hwnd: HWND,
    state: Box<RefCell<IndicatorState>>,
}

impl Indicator {
    /// Создаёт скрытое layered/topmost окно.
    pub fn create(config: &Config) -> Result<Self, IndicatorError> {
        let instance = unsafe { GetModuleHandleW(None) }?;
        let hinstance = HINSTANCE(instance.0);
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();

        let window_class = WNDCLASSW {
            lpfnWndProc: Some(indicator_proc),
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: INDICATOR_CLASS,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&window_class);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                INDICATOR_CLASS,
                INDICATOR_TITLE,
                WS_POPUP,
                0,
                0,
                140,
                100,
                None,
                None,
                Some(hinstance),
                None,
            )
        }?;

        if let Err(error) = unsafe {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), config.indicator.opacity_u8(), LWA_ALPHA)
        } {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(IndicatorError::Windows(error));
        }

        let corner = DWMWCP_ROUND;
        if let Err(error) = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const DWM_WINDOW_CORNER_PREFERENCE as *const c_void,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        } {
            log::debug!("индикатор: DWM rounded corners недоступны: {error}");
        }

        let mut raw_state = IndicatorState::new(config);
        raw_state.has_dwm_border = apply_dwm_border(hwnd, raw_state.theme.frame);
        let state = Box::new(RefCell::new(raw_state));
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (&*state as *const RefCell<IndicatorState>).cast::<c_void>() as isize,
            );
        }

        Ok(Self { hwnd, state })
    }

    /// Обновляет конфиг без пересоздания окна.
    pub fn set_config(&mut self, config: &Config) {
        let (opacity, plan) = {
            let mut state = self.state.borrow_mut();
            state.config = config.indicator.clone();
            let opacity = state.visible.then(|| state.config.opacity_u8());
            let plan = state.prepare_refresh();
            (opacity, plan)
        };
        if let Some(opacity) = opacity {
            let _ =
                unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), opacity, LWA_ALPHA) };
        }
        if let Some(plan) = plan {
            apply_refresh(self.hwnd, plan);
        }
    }

    /// Показывает индикатор с подсветкой `highlight`.
    pub fn show(&mut self, highlight: Hkl) {
        let plan = {
            let mut state = self.state.borrow_mut();
            state.prepare_show(highlight)
        };
        let Some(plan) = plan else {
            return;
        };

        apply_placement(self.hwnd, plan.placement);
        apply_dwm_border(self.hwnd, plan.border_color);
        if let Err(error) =
            unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), plan.opacity, LWA_ALPHA) }
        {
            log::warn!("индикатор: прозрачность не применилась: {error}");
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
            let _ = KillTimer(Some(self.hwnd), TIMER_HIDE);
            let _ = KillTimer(Some(self.hwnd), TIMER_FALLBACK_HIDE);
            // Страховка срабатывает даже если Win-up потерян или хук отключён.
            let _ = SetTimer(Some(self.hwnd), TIMER_FALLBACK_HIDE, plan.fallback_ms, None);
            if let Some(hide_ms) = plan.hide_ms {
                let _ = SetTimer(Some(self.hwnd), TIMER_HIDE, hide_ms, None);
            }
        }
    }

    /// Скрывает индикатор с учётом min-visible.
    pub fn hide(&mut self) {
        let action = {
            let mut state = self.state.borrow_mut();
            state.prepare_hide()
        };
        execute_hide_action(self.hwnd, action);
    }

    /// Скрывает немедленно (shutdown/selftest).
    pub fn hide_now(&mut self) {
        {
            let mut state = self.state.borrow_mut();
            state.prepare_hide_now();
        }
        execute_hide_now(self.hwnd);
    }

    /// Реальная видимость окна через Win32.
    pub fn is_visible(&self) -> bool {
        !self.hwnd.is_invalid() && unsafe { IsWindowVisible(self.hwnd) }.0 != 0
    }
}

impl Drop for Indicator {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Ошибка создания индикатора.
#[derive(Debug, Error)]
pub enum IndicatorError {
    #[error("индикатор: {0}")]
    Windows(#[from] windows::core::Error),
}

/// `WM_SETTINGCHANGE` с `lParam = "ImmersiveColorSet"` (или без строки)
/// означает смену системной темы/акцента. Прочие настройки не перерисовывают
/// индикатор.
fn is_theme_setting(name: Option<&str>) -> bool {
    match name {
        None => true,
        Some(value) => value.eq_ignore_ascii_case("ImmersiveColorSet"),
    }
}

/// Читает wide-строку из `lParam` (ограничение 256 символов, чтобы не уйти
/// по битому указателю).
fn setting_change_name(lparam: LPARAM) -> Option<String> {
    if lparam.0 == 0 {
        return None;
    }
    let pointer = lparam.0 as *const u16;
    let mut len = 0usize;
    while len < 256 {
        let unit = unsafe { *pointer.add(len) };
        if unit == 0 {
            break;
        }
        len += 1;
    }
    let units = unsafe { std::slice::from_raw_parts(pointer, len) };
    Some(String::from_utf16_lossy(units))
}

unsafe extern "system" fn indicator_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<IndicatorState>;
    if raw.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let cell = unsafe { &*raw };

    match message {
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut paint) };
            if let Ok(state) = cell.try_borrow() {
                state.paint(hwnd, hdc);
            }
            unsafe {
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wparam.0 == TIMER_FALLBACK_HIDE {
                if hook::win_down() && hook::physical_win_down() {
                    let delay = match cell.try_borrow() {
                        Ok(state) => fallback_hide_delay(&state.config),
                        Err(_) => return LRESULT(0),
                    };
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_FALLBACK_HIDE, delay, None);
                    }
                } else {
                    match cell.try_borrow_mut() {
                        Ok(mut state) => state.prepare_hide_now(),
                        Err(_) => return LRESULT(0),
                    }
                    execute_hide_now(hwnd);
                }
            } else if wparam.0 == TIMER_HIDE {
                if hook::win_down() && hook::physical_win_down() {
                    return LRESULT(0);
                }
                let action = match cell.try_borrow_mut() {
                    Ok(mut state) => state.prepare_hide(),
                    Err(_) => return LRESULT(0),
                };
                execute_hide_action(hwnd, action);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_DPICHANGED => {
            // Метрики/шрифт пересчитываются из DPI монитора, окно заново
            // центрируется; скрытый индикатор ресурсы не трогает зря.
            let plan = match cell.try_borrow_mut() {
                Ok(mut state) => state.prepare_refresh(),
                Err(_) => return LRESULT(0),
            };
            if let Some(plan) = plan {
                apply_refresh(hwnd, plan);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if is_theme_setting(setting_change_name(lparam).as_deref()) {
                let plan = match cell.try_borrow_mut() {
                    Ok(mut state) => state.prepare_refresh(),
                    Err(_) => return LRESULT(0),
                };
                if let Some(plan) = plan {
                    apply_refresh(hwnd, plan);
                }
            }
            LRESULT(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            let plan = match cell.try_borrow_mut() {
                Ok(mut state) => state.prepare_refresh(),
                Err(_) => return LRESULT(0),
            };
            if let Some(plan) = plan {
                apply_refresh(hwnd, plan);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_scale_with_dpi() {
        let at_100 = Metrics::for_layouts(3, 1.0);
        assert_eq!(at_100.width, 140);
        assert_eq!(at_100.height, 16 + 28 * 3);
        assert_eq!(at_100.padding, 8);
        assert_eq!(at_100.row_height, 28);
        assert_eq!(at_100.radius, 6);
        assert_eq!(at_100.font_height, -15);

        let at_150 = Metrics::for_layouts(3, 1.5);
        assert_eq!(at_150.width, 210);
        assert_eq!(at_150.height, 24 + 42 * 3);
        assert_eq!(at_150.padding, 12);
        assert_eq!(at_150.row_height, 42);
        assert_eq!(at_150.radius, 9);
        assert_eq!(at_150.font_height, -23);
    }

    #[test]
    fn theme_setting_only_reacts_to_immersive_color_set() {
        assert!(is_theme_setting(None));
        assert!(is_theme_setting(Some("ImmersiveColorSet")));
        assert!(is_theme_setting(Some("immersivecolorset")));
        assert!(!is_theme_setting(Some("Environment")));
        assert!(!is_theme_setting(Some("")));
    }

    #[test]
    fn metrics_scale_at_two_hundred_percent() {
        let metrics = Metrics::for_layouts(2, 2.0);
        assert_eq!(metrics.width, 280);
        assert_eq!(metrics.height, 32 + 56 * 2);
        assert_eq!(metrics.padding, 16);
        assert_eq!(metrics.row_height, 56);
        assert_eq!(metrics.radius, 12);
        assert_eq!(metrics.font_height, -30);
    }

    #[test]
    fn metrics_keep_at_least_one_row() {
        let metrics = Metrics::for_layouts(0, 1.0);
        assert_eq!(metrics.height, 16 + 28);
    }

    #[test]
    fn scale_is_clamped_to_sane_range() {
        assert_eq!(Metrics::for_layouts(1, 0.0), Metrics::for_layouts(1, 0.5));
        assert_eq!(Metrics::for_layouts(1, 10.0), Metrics::for_layouts(1, 4.0));
    }

    #[test]
    fn normal_hide_never_beats_min_visible() {
        let fast = IndicatorConfig {
            hide_delay_ms: 50,
            min_visible_ms: 80,
            ..IndicatorConfig::default()
        };
        assert_eq!(normal_hide_delay(&fast), 80);

        let normal = IndicatorConfig {
            hide_delay_ms: 150,
            min_visible_ms: 80,
            ..IndicatorConfig::default()
        };
        assert_eq!(normal_hide_delay(&normal), 150);
    }

    #[test]
    fn fallback_hide_is_2000ms_or_min_visible() {
        let default_min = IndicatorConfig {
            min_visible_ms: 80,
            ..IndicatorConfig::default()
        };
        assert_eq!(fallback_hide_delay(&default_min), FALLBACK_HIDE_MS);

        let long_min = IndicatorConfig {
            min_visible_ms: 3000,
            ..IndicatorConfig::default()
        };
        assert_eq!(fallback_hide_delay(&long_min), 3000);
    }
}
