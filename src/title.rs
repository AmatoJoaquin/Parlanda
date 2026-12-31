//! La barra de título, dibujada por la app para que sea una sola pieza con el resto. Windows sigue
//! haciendo lo suyo: mover, acomodar en los bordes, agrandar con doble clic y el menú del clic derecho.

use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use egui::{
    Align, Button, Color32, CornerRadius, FontId, Frame, Layout, Margin, Panel, RichText, Sense, Stroke, Ui,
    ViewportCommand, WidgetInfo, WidgetType, pos2, vec2,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

use crate::ui::icon;

const TALL: f32 = 40.0;
const LOGO: f32 = 26.0;
const WIDE: f32 = 46.0;

/// Hasta dónde llega la barra y dónde empiezan sus botones, en píxeles. Hay una sola ventana.
static BOTTOM: AtomicI32 = AtomicI32::new(0);
static BUTTONS: AtomicI32 = AtomicI32::new(0);

/// Sin esto la ventana no se puede mover ni estirar: ya no tiene los bordes de Windows.
pub fn attach(window: HWND) {
    let done = unsafe { SetWindowSubclass(window, Some(messages), 1, 0) };
    if !done.as_bool() {
        crate::guard::log("no se pudo preparar la barra de título");
    }
}

/// A pantalla completa no hay barra. Cada cuadro empieza así, y `show` la pone.
pub fn clear() {
    BOTTOM.store(0, Relaxed);
}

unsafe extern "system" fn messages(
    window: HWND, message: u32, w: WPARAM, l: LPARAM, _: usize, _: usize,
) -> LRESULT {
    unsafe {
        if message == WM_NCHITTEST {
            let mut at = POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 };
            let mut area = RECT::default();
            if ScreenToClient(window, &mut at).as_bool() && GetClientRect(window, &mut area).is_ok() {
                let bar = (BOTTOM.load(Relaxed), BUTTONS.load(Relaxed));
                let edge = if IsZoomed(window).as_bool() { 0 } else { bar.0 / 7 };
                return LRESULT(part(at, area, bar, edge) as isize);
            }
        }
        DefSubclassProc(window, message, w, l)
    }
}

/// Qué parte de la ventana es ese punto. `edge` es el grueso del borde del que se estira.
fn part(at: POINT, area: RECT, (bottom, buttons): (i32, i32), edge: i32) -> u32 {
    if bottom == 0 {
        return HTCLIENT;
    }
    if edge == 0 {
        return if at.y < bottom && at.x < buttons { HTCAPTION } else { HTCLIENT };
    }
    // Las esquinas son más largas que el borde: si no, cuesta acertarles.
    let near = |on_edge: bool| if on_edge { edge * 2 } else { edge };
    let (up, down) = (at.y < edge, at.y >= area.bottom - edge);
    let (left, right) = (at.x < near(up || down), at.x >= area.right - near(up || down));
    let (up, down) = (at.y < near(left || right), at.y >= area.bottom - near(left || right));
    match (up, down, left, right) {
        (true, _, true, _) => HTTOPLEFT,
        (true, _, _, true) => HTTOPRIGHT,
        (_, true, true, _) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, ..) => HTTOP,
        (_, true, ..) => HTBOTTOM,
        (_, _, true, _) => HTLEFT,
        (_, _, _, true) => HTRIGHT,
        _ if at.y < bottom && at.x < buttons => HTCAPTION,
        _ => HTCLIENT,
    }
}

/// Va después del fondo de la ventana, que pasa por detrás.
pub fn show(ui: &mut Ui) {
    let bar = Panel::top("titulo").exact_size(TALL).resizable(false).show_separator_line(false);
    let bar = bar.frame(Frame::new().inner_margin(Margin { left: 14, ..Margin::ZERO })).show(ui, |ui| {
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let (place, _) = ui.allocate_exact_size(vec2(LOGO, LOGO), Sense::hover());
            logo(ui.painter(), place);
            ui.add_space(2.0);
            ui.label(RichText::new("Parlanda").font(FontId::new(15.0, egui::FontFamily::Name("semibold".into()))));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let big = ui.input(|i| i.viewport().maximized).unwrap_or(false);
                let size = if big { (icon::RESTORE, "Restaurar") } else { (icon::MAXIMIZE, "Maximizar") };
                let close = Color32::from_rgb(0xC4, 0x2B, 0x1C);
                if button(ui, icon::REMOVE, "Cerrar", Some(close)) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
                if button(ui, size.0, size.1, None) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!big));
                }
                if button(ui, icon::MINIMIZE, "Minimizar", None) {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                ui.min_rect().left()
            })
            .inner
        })
        .inner
    });
    let pixels = ui.ctx().pixels_per_point();
    BOTTOM.store((bar.response.rect.bottom() * pixels) as i32, Relaxed);
    BUTTONS.store((bar.inner * pixels) as i32, Relaxed);
}

fn button(ui: &mut Ui, glyph: &str, name: &str, over: Option<Color32>) -> bool {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        if let Some(over) = over {
            widgets.hovered.weak_bg_fill = over;
            widgets.active.weak_bg_fill = over.gamma_multiply(0.8);
        }
        for state in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active] {
            state.corner_radius = CornerRadius::ZERO;
            state.bg_stroke = Stroke::NONE;
        }
        ui.spacing_mut().button_padding = vec2(0.0, 0.0);
        let button = ui.add_sized(vec2(WIDE, TALL), Button::new(RichText::new(glyph).size(13.0)));
        button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
        button.clicked()
    })
    .inner
}

/// El mismo dibujo que `assets/logo.svg`, nítido en cualquier tamaño.
fn logo(painter: &egui::Painter, place: egui::Rect) {
    let one = place.width() / 256.0;
    let at = |x: f32, y: f32| place.min + vec2(x, y) * one;
    let dark = Color32::from_rgb(0x1C, 0x1A, 0x17);
    painter.rect_filled(place, 58.0 * one, Color32::from_rgb(0xF4, 0xB0, 0x4A));
    painter.rect_filled(egui::Rect::from_min_max(at(56.0, 32.0), at(106.0, 224.0)), 25.0 * one, dark);
    let light = Color32::from_rgb(0xFF, 0xF6, 0xE4);
    for (x, y, color) in [(137.4, 57.2, dark), (177.3, 93.2, light), (177.3, 146.8, dark), (137.4, 182.8, dark)] {
        painter.circle_filled(pos2(at(x, y).x, at(x, y).y), 23.5 * one, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_moves_from_the_bar_and_stretches_from_its_edges() {
        let area = RECT { left: 0, top: 0, right: 1000, bottom: 600 };
        let at = |x, y, edge| part(POINT { x, y }, area, (40, 860), edge);
        assert_eq!(at(300, 20, 5), HTCAPTION);
        assert_eq!(at(900, 20, 5), HTCLIENT, "los botones los atiende la app");
        assert_eq!(at(300, 41, 5), HTCLIENT);
        assert_eq!((at(300, 2, 5), at(2, 300, 5), at(998, 300, 5), at(300, 598, 5)), (HTTOP, HTLEFT, HTRIGHT, HTBOTTOM));
        assert_eq!((at(8, 2, 5), at(998, 8, 5), at(2, 592, 5), at(992, 598, 5)), (HTTOPLEFT, HTTOPRIGHT, HTBOTTOMLEFT, HTBOTTOMRIGHT));
        // Agrandada, el botón de cerrar llega hasta la esquina de la pantalla.
        assert_eq!((at(999, 0, 0), at(300, 0, 0), at(300, -3, 0)), (HTCLIENT, HTCAPTION, HTCAPTION));
        assert_eq!(part(POINT { x: 300, y: 2 }, area, (0, 860), 5), HTCLIENT, "a pantalla completa no hay barra");
    }
}
