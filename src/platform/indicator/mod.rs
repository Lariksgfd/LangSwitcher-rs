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
    DEFAULT_CHARSET, DEFAULT_PITCH, DeleteObject, EndPaint, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD,
    HBRUSH, HFONT, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, UpdateWindow,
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
const TIMER_ANIM: usize = 3;
const FALLBACK_HIDE_MS: u32 = 2000;
const ANIM_INTERVAL_MS: u32 = 16;
const FADE_IN_MS: u32 = 85;
const FADE_OUT_MS: u32 = 110;
const BASE_WIDTH: f64 = 212.0;
const BASE_PADDING: f64 = 10.0;
const BASE_ROW: f64 = 36.0;
const BASE_ROW_GAP: f64 = 4.0;
const BASE_RADIUS: f64 = 8.0;
const BASE_BADGE_RADIUS: f64 = 5.0;
const BASE_BAR_INSET: f64 = 8.0;
const BASE_BAR_WIDTH: f64 = 3.0;
const BASE_BAR_HEIGHT: f64 = 16.0;
const BASE_BADGE_OFFSET: f64 = 18.0;
const BASE_BADGE_WIDTH: f64 = 34.0;
const BASE_BADGE_HEIGHT: f64 = 22.0;
const BASE_NAME_OFFSET: f64 = 62.0;
const BASE_CODE_FONT: f64 = 12.0;
const BASE_NAME_FONT: f64 = 14.0;

/// Вычисляет текущую прозрачность с кубическим ease-out и признак завершения.
pub fn anim_alpha(from: u8, to: u8, elapsed_ms: u32, duration_ms: u32) -> (u8, bool) {
    if duration_ms == 0 || elapsed_ms >= duration_ms {
        return (to, true);
    }
    let t = (elapsed_ms as f64 / duration_ms as f64).clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    let value = (from as f64 + (to as f64 - from as f64) * eased)
        .round()
        .clamp(0.0, 255.0) as u8;
    (value, false)
}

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
    pub row_gap: i32,
    pub radius: i32,
    pub badge_radius: i32,
    pub bar_inset: i32,
    pub bar_width: i32,
    pub bar_height: i32,
    pub badge_offset: i32,
    pub badge_width: i32,
    pub badge_height: i32,
    pub name_offset: i32,
    pub code_font_height: i32,
    pub name_font_height: i32,
}

impl Metrics {
    /// Считает размеры для `count` строк при масштабе `scale` (1.0 = 96 DPI).
    pub fn for_layouts(count: usize, scale: f64) -> Self {
        let scale = scale.clamp(0.5, 4.0);
        let padding = (BASE_PADDING * scale).round() as i32;
        let row_height = (BASE_ROW * scale).round() as i32;
        let row_gap = (BASE_ROW_GAP * scale).round() as i32;
        let rows = count.max(1) as i32;
        Self {
            width: (BASE_WIDTH * scale).round() as i32,
            height: padding * 2 + row_height * rows + row_gap * (rows - 1),
            padding,
            row_height,
            row_gap,
            radius: (BASE_RADIUS * scale).round().max(1.0) as i32,
            badge_radius: (BASE_BADGE_RADIUS * scale).round().max(1.0) as i32,
            bar_inset: (BASE_BAR_INSET * scale).round() as i32,
            bar_width: (BASE_BAR_WIDTH * scale).round().max(1.0) as i32,
            bar_height: (BASE_BAR_HEIGHT * scale).round().max(1.0) as i32,
            badge_offset: (BASE_BADGE_OFFSET * scale).round() as i32,
            badge_width: (BASE_BADGE_WIDTH * scale).round().max(1.0) as i32,
            badge_height: (BASE_BADGE_HEIGHT * scale).round().max(1.0) as i32,
            name_offset: (BASE_NAME_OFFSET * scale).round() as i32,
            code_font_height: -((BASE_CODE_FONT * scale).round() as i32),
            name_font_height: -((BASE_NAME_FONT * scale).round() as i32),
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
    start_anim: bool,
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
    StartFadeOut,
    HideNow,
}

enum AnimState {
    Idle,
    FadingIn { started: Instant, from: u8, to: u8 },
    FadingOut { started: Instant, from: u8 },
}

enum AnimStep {
    Alpha { alpha: u8, stop_timer: bool },
    HideDone,
    StopTimer,
}

struct IndicatorState {
    config: IndicatorConfig,
    layouts: Vec<Hkl>,
    highlight: Hkl,
    visible: bool,
    shown_at: Instant,
    anim: AnimState,
    current_alpha: u8,
    has_dwm_border: bool,
    theme: Theme,
    metrics: Metrics,
    bg: HBRUSH,
    frame: HBRUSH,
    font_code: HFONT,
    font_name_active: HFONT,
    font_name_muted: HFONT,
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
            anim: AnimState::Idle,
            current_alpha: 0,
            has_dwm_border: false,
            metrics: Metrics::for_layouts(1, 1.0),
            bg: HBRUSH(ptr::null_mut()),
            frame: HBRUSH(ptr::null_mut()),
            font_code: HFONT(ptr::null_mut()),
            font_name_active: HFONT(ptr::null_mut()),
            font_name_muted: HFONT(ptr::null_mut()),
        }
    }

    fn prepare_show(&mut self, highlight: Hkl) -> Option<ShowPlan> {
        self.layouts = collect_all_layouts();
        if self.layouts.is_empty() {
            log::warn!("индикатор: не найдено ни одной раскладки");
            return None;
        }

        let was_visible = self.visible;
        self.highlight = highlight;
        self.refresh_resources();
        let now = Instant::now();
        self.visible = true;
        self.shown_at = now;

        let target_opacity = self.config.opacity_u8();
        let (opacity, start_anim) = if !was_visible {
            let start = 24u8.min(target_opacity);
            self.anim = AnimState::FadingIn {
                started: now,
                from: start,
                to: target_opacity,
            };
            self.current_alpha = start;
            (start, start != target_opacity)
        } else {
            self.anim = AnimState::Idle;
            self.current_alpha = target_opacity;
            (target_opacity, false)
        };

        Some(ShowPlan {
            placement: self.placement(),
            border_color: self.theme.frame,
            opacity,
            start_anim,
            fallback_ms: fallback_hide_delay(&self.config),
            hide_ms: (!hook::win_down()).then(|| normal_hide_delay(&self.config)),
        })
    }

    fn prepare_hide(&mut self) -> HideAction {
        if !self.visible {
            return HideAction::None;
        }
        if matches!(self.anim, AnimState::FadingOut { .. }) {
            return HideAction::None;
        }

        let elapsed = self.shown_at.elapsed().as_millis() as u32;
        let min_visible_ms = self.config.min_visible_ms_u32();
        if elapsed < min_visible_ms {
            HideAction::Delay((min_visible_ms - elapsed).max(1))
        } else if self.current_alpha == 0 {
            self.visible = false;
            self.highlight = Hkl::NONE;
            self.anim = AnimState::Idle;
            HideAction::HideNow
        } else {
            self.anim = AnimState::FadingOut {
                started: Instant::now(),
                from: self.current_alpha,
            };
            HideAction::StartFadeOut
        }
    }

    fn prepare_hide_now(&mut self) {
        self.visible = false;
        self.highlight = Hkl::NONE;
        self.anim = AnimState::Idle;
        self.current_alpha = 0;
    }

    fn step_anim(&mut self) -> AnimStep {
        match self.anim {
            AnimState::Idle => AnimStep::StopTimer,
            AnimState::FadingIn { started, from, to } => {
                let elapsed = started.elapsed().as_millis() as u32;
                let (alpha, finished) = anim_alpha(from, to, elapsed, FADE_IN_MS);
                self.current_alpha = alpha;
                if finished {
                    self.anim = AnimState::Idle;
                }
                AnimStep::Alpha {
                    alpha,
                    stop_timer: finished,
                }
            }
            AnimState::FadingOut { started, from } => {
                let elapsed = started.elapsed().as_millis() as u32;
                let (alpha, finished) = anim_alpha(from, 0, elapsed, FADE_OUT_MS);
                self.current_alpha = alpha;
                if finished {
                    self.anim = AnimState::Idle;
                    self.visible = false;
                    self.highlight = Hkl::NONE;
                    AnimStep::HideDone
                } else {
                    AnimStep::Alpha {
                        alpha,
                        stop_timer: false,
                    }
                }
            }
        }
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
            font_code: self.font_code,
            font_name_active: self.font_name_active,
            font_name_muted: self.font_name_muted,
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
        self.font_code = create_ui_font(self.metrics.code_font_height, FW_SEMIBOLD.0 as i32);
        self.font_name_active = create_ui_font(self.metrics.name_font_height, FW_MEDIUM.0 as i32);
        self.font_name_muted = create_ui_font(self.metrics.name_font_height, FW_NORMAL.0 as i32);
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
        for font in [
            &mut self.font_code,
            &mut self.font_name_active,
            &mut self.font_name_muted,
        ] {
            if !font.0.is_null() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
                *font = HFONT(ptr::null_mut());
            }
        }
    }
}

fn create_ui_font(height: i32, weight: i32) -> HFONT {
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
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
    if font.0.is_null() {
        log::warn!("индикатор: не удалось создать шрифт Segoe UI");
    }
    font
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
        HideAction::StartFadeOut => unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_HIDE);
            let _ = KillTimer(Some(hwnd), TIMER_FALLBACK_HIDE);
            let _ = SetTimer(Some(hwnd), TIMER_ANIM, ANIM_INTERVAL_MS, None);
        },
        HideAction::HideNow => execute_hide_now(hwnd),
    }
}

fn execute_hide_now(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_HIDE);
        let _ = KillTimer(Some(hwnd), TIMER_FALLBACK_HIDE);
        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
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
            let opacity = if state.visible {
                let target = state.config.opacity_u8();
                match &mut state.anim {
                    AnimState::Idle => {
                        state.current_alpha = target;
                        Some(target)
                    }
                    AnimState::FadingIn { to, .. } => {
                        *to = target;
                        None
                    }
                    AnimState::FadingOut { .. } => None,
                }
            } else {
                None
            };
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
            if plan.start_anim {
                let _ = SetTimer(Some(self.hwnd), TIMER_ANIM, ANIM_INTERVAL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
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
            } else if wparam.0 == TIMER_ANIM {
                let step = match cell.try_borrow_mut() {
                    Ok(mut state) => state.step_anim(),
                    Err(_) => return LRESULT(0),
                };
                match step {
                    AnimStep::Alpha { alpha, stop_timer } => unsafe {
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                        if stop_timer {
                            let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                        }
                    },
                    AnimStep::HideDone => unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    },
                    AnimStep::StopTimer => unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                    },
                }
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
        assert_eq!(at_100.width, 212);
        assert_eq!(at_100.height, 20 + 36 * 3 + 4 * 2);
        assert_eq!(at_100.padding, 10);
        assert_eq!(at_100.row_height, 36);
        assert_eq!(at_100.row_gap, 4);
        assert_eq!(at_100.radius, 8);
        assert_eq!(at_100.badge_radius, 5);
        assert_eq!(at_100.bar_inset, 8);
        assert_eq!(at_100.bar_width, 3);
        assert_eq!(at_100.bar_height, 16);
        assert_eq!(at_100.badge_offset, 18);
        assert_eq!(at_100.badge_width, 34);
        assert_eq!(at_100.badge_height, 22);
        assert_eq!(at_100.name_offset, 62);
        assert_eq!(at_100.code_font_height, -12);
        assert_eq!(at_100.name_font_height, -14);

        let at_150 = Metrics::for_layouts(3, 1.5);
        assert_eq!(at_150.width, 318);
        assert_eq!(at_150.height, 30 + 54 * 3 + 6 * 2);
        assert_eq!(at_150.padding, 15);
        assert_eq!(at_150.row_height, 54);
        assert_eq!(at_150.row_gap, 6);
        assert_eq!(at_150.radius, 12);
        assert_eq!(at_150.badge_radius, 8);
        assert_eq!(at_150.code_font_height, -18);
        assert_eq!(at_150.name_font_height, -21);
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
        assert_eq!(metrics.width, 424);
        assert_eq!(metrics.height, 40 + 72 * 2 + 8);
        assert_eq!(metrics.padding, 20);
        assert_eq!(metrics.row_height, 72);
        assert_eq!(metrics.row_gap, 8);
        assert_eq!(metrics.radius, 16);
        assert_eq!(metrics.code_font_height, -24);
        assert_eq!(metrics.name_font_height, -28);
    }

    #[test]
    fn metrics_keep_at_least_one_row() {
        let metrics = Metrics::for_layouts(0, 1.0);
        assert_eq!(metrics.height, 20 + 36);
    }

    #[test]
    fn anim_alpha_interpolates_cubic_ease_out() {
        let (start, done_start) = anim_alpha(24, 240, 0, 85);
        assert_eq!(start, 24);
        assert!(!done_start);

        let (mid, done_mid) = anim_alpha(24, 240, 42, 85);
        assert!(mid > 132 && mid < 240);
        assert!(!done_mid);

        let (end, done_end) = anim_alpha(24, 240, 85, 85);
        assert_eq!(end, 240);
        assert!(done_end);

        let (fade_out_end, done_out) = anim_alpha(240, 0, 200, 110);
        assert_eq!(fade_out_end, 0);
        assert!(done_out);

        let (instant, done_instant) = anim_alpha(24, 240, 0, 0);
        assert_eq!(instant, 240);
        assert!(done_instant);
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
