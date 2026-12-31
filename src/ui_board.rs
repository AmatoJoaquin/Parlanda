//! La pizarra en la sala: cómo se ve, y con qué dibuja quien da la clase.

use super::*;
use crate::board::{Board, Piece, Point, Surface};

/// Los colores, en el orden en que viajan: agregar solo al final.
const INKS: [(Color32, &str); 6] = [
    (Color32::from_rgb(0xF4, 0xF4, 0xF2), "Blanco"),
    (ACCENT, "Amarillo"),
    (Color32::from_rgb(0xF0, 0x5A, 0x55), "Rojo"),
    (LIVE, "Verde"),
    (Color32::from_rgb(0x5A, 0xA9, 0xF5), "Azul"),
    (Color32::from_rgb(0x12, 0x13, 0x16), "Negro"),
];
/// Los grosores, en partes del ancho de la hoja.
const WIDTHS: [(f32, &str); 3] = [(0.0022, "Trazo fino"), (0.0045, "Trazo medio"), (0.012, "Trazo grueso")];
const SHEET: Color32 = Color32::from_rgb(0x1D, 0x20, 0x26);

/// Dónde está la hoja, y qué parte de ella se ve.
#[derive(Clone, Copy)]
pub struct Sheet {
    pub place: egui::Rect,
    pub visible: egui::Rect,
}

impl Sheet {
    fn whole(place: egui::Rect) -> Self {
        Self { place, visible: egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)) }
    }

    fn scale(&self) -> Vec2 {
        self.place.size() / self.visible.size()
    }

    fn at(&self, (x, y): Point) -> egui::Pos2 {
        let part = vec2(x as f32, y as f32) / u16::MAX as f32;
        self.place.min + (part - self.visible.min.to_vec2()) * self.scale()
    }

    /// Lo que cae afuera se lleva al borde.
    fn point(&self, at: egui::Pos2) -> Point {
        let part = self.visible.min.to_vec2() + (at - self.place.min) / self.scale();
        let whole = |part: f32| (part.clamp(0.0, 1.0) * u16::MAX as f32).round() as u16;
        (whole(part.x), whole(part.y))
    }
}

/// Dibuja lo que hay en la pizarra de `who`.
pub fn paint(room: &Room, who: Option<EndpointId>, ui: &Ui, sheet: Sheet) {
    let painter = ui.painter_at(sheet.place);
    room.with_boards(|whose, board| {
        if whose == who {
            board.strokes().iter().for_each(|stroke| paint_stroke(&painter, stroke, sheet));
        }
    });
}

fn paint_stroke(painter: &egui::Painter, stroke: &Piece, sheet: Sheet) {
    // Una versión más nueva puede tener más colores.
    let (color, _) = INKS[stroke.ink as usize % INKS.len()];
    let (width, _) = WIDTHS[stroke.wide as usize % WIDTHS.len()];
    let width = (width * sheet.scale().x).max(1.2);
    let points: Vec<_> = stroke.points.iter().map(|point| sheet.at(*point)).collect();
    // Las puntas, redondas.
    for end in points.first().into_iter().chain(points.last()) {
        painter.circle_filled(*end, width / 2.0, color);
    }
    if points.len() > 1 {
        painter.add(egui::Shape::line(points, Stroke::new(width, color)));
    }
}

/// Lo que se pidió una vez y falta confirmar: no se puede deshacer.
#[derive(Clone, Copy, PartialEq)]
enum Sure {
    Clear,
    Close,
}

/// Con qué se dibuja.
pub struct Pen {
    ink: u8,
    wide: u8,
    erasing: bool,
    /// El número del último trazo: no se repiten en toda la sala.
    last: u32,
    /// Hasta dónde llegó lo que se está dibujando o borrando.
    at: Option<egui::Pos2>,
    full: bool,
    sure: Option<Sure>,
}

impl Default for Pen {
    fn default() -> Self {
        Self { ink: 0, wide: 1, erasing: false, last: 0, at: None, full: false, sure: None }
    }
}

impl Pen {
    pub fn open(&mut self, room: &Room, surface: Surface) {
        // Sobre una pantalla, que suele ser clara, el blanco no se vería.
        *self = Self { ink: if surface == Surface::Blank { 0 } else { 2 }, last: self.last, ..Self::default() };
        room.set_board(Some(surface));
    }

    /// La primera vez pregunta, si hay algo dibujado.
    pub fn close(&mut self, room: &Room) {
        if self.sure == Some(Sure::Close) || mine(room, |board| board.strokes().is_empty()) != Some(false) {
            self.sure = None;
            room.set_board(None);
        } else {
            self.sure = Some(Sure::Close);
        }
    }

    pub fn is_closing(&self) -> bool {
        self.sure == Some(Sure::Close)
    }

    /// Colores, grosor y lo demás, en una fila de 32 de alto.
    pub fn tools(&mut self, ui: &mut Ui, room: &Arc<Room>, surface: Surface) {
        const SIZE: f32 = 32.0;
        let inks: &[u8] = if surface == Surface::Blank { &[0, 1, 2, 3, 4] } else { &[2, 1, 3, 4, 0, 5] };
        row(ui, SIZE, |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for ink in inks {
                let (color, name) = INKS[*ink as usize];
                let on = self.ink == *ink && !self.erasing;
                let (place, chip) = ui.allocate_exact_size(vec2(24.0, SIZE), Sense::click());
                chip.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, name));
                ui.painter().circle(place.center(), 7.5, color, Stroke::new(1.0, TRACK));
                if on || chip.has_focus() || chip.hovered() {
                    let ring = if on { TEXT } else { TRACK };
                    ui.painter().circle_stroke(place.center(), 10.5, Stroke::new(1.5, ring));
                }
                if chip.on_hover_text(name).clicked() {
                    (self.ink, self.erasing) = (*ink, false);
                }
            }
            let (_, name) = WIDTHS[self.wide as usize];
            let wide = icon_button(ui, "", name, &format!("{name}. Toca para cambiarlo."), SIZE);
            ui.painter().circle_filled(wide.rect.center(), [1.8, 3.2, 6.0][self.wide as usize], TEXT);
            if wide.clicked() {
                self.wide = (self.wide + 1) % WIDTHS.len() as u8;
            }
            let look = |ui: &mut Ui, on: bool, (fill, color): Look, glyph: &str, name: &str, hint: &str| {
                let text = RichText::new(glyph).size(SIZE * 0.45);
                let button = if on { Button::new(text.color(color)).fill(fill) } else { Button::new(text) };
                let button = square(ui, button, SIZE);
                button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
                button.on_hover_text(hint).clicked()
            };
            if look(ui, self.erasing, ON, icon::ERASER, "Goma", "Goma: borra el trazo entero que toque") {
                self.erasing = !self.erasing;
            }
            if look(ui, false, ON, icon::UNDO, "Quitar el último trazo", "Quitar el último trazo")
                && let Some(last) = mine(room, |board| board.strokes().last().map(|stroke| stroke.id)).flatten()
            {
                room.erase(&[last]);
                self.full = false;
            }
            let sure = self.sure == Some(Sure::Clear);
            let name = if sure { "Sí, borrar todo" } else { "Borrar todo" };
            let hint = if sure { "Toca otra vez para borrar todo" } else { name };
            if look(ui, sure, OFF, icon::TRASH, name, hint) {
                let empty = mine(room, |board| board.strokes().is_empty()) == Some(true);
                if sure {
                    room.set_board(Some(surface));
                    self.full = false;
                }
                self.sure = (!sure && !empty).then_some(Sure::Clear);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sure = self.is_closing();
                let name = if sure { "Sí, cerrar la pizarra" } else { "Cerrar la pizarra" };
                let hint = if sure { "Toca otra vez para cerrarla: se borra lo dibujado" } else { name };
                if look(ui, sure, OFF, icon::REMOVE, name, hint) {
                    self.close(room);
                }
                let missing = room.members().iter().filter(|m| !m.board && m.link != Link::Lost).count();
                let text = match (self.sure, missing) {
                    (Some(Sure::Clear), _) => "¿Borrar todo?".into(),
                    (Some(Sure::Close), _) => "¿Cerrar y borrar?".into(),
                    _ if self.full => "Está llena: borra algo".into(),
                    (_, 0) => return,
                    (_, 1) => "1 persona no la ve: tiene que actualizar".into(),
                    (_, n) => format!("{n} personas no la ven: tienen que actualizar"),
                };
                let text: String = text;
                ui.add(Label::new(RichText::new(&text).small().color(ACCENT)).truncate()).on_hover_text(&text);
            });
        });
    }

    /// Lo que se hace con el mouse sobre la hoja.
    pub fn draw(&mut self, ui: &Ui, room: &Arc<Room>, response: &Response, sheet: Sheet) {
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if !response.is_pointer_button_down_on() {
            self.at = None;
            return;
        }
        // Cada movimiento y no solo el último: en un trazo rápido hay varios por cuadro.
        let mut path: Vec<_> = ui.input(|i| {
            let moves = i.events.iter().filter_map(|event| match event {
                egui::Event::PointerMoved(at) => Some(*at),
                _ => None,
            });
            moves.collect()
        });
        if self.at.is_none() {
            let Some(start) = ui.input(|i| i.pointer.press_origin()) else { return };
            path = vec![start];
            self.last += 1;
            self.sure = None;
        }
        /// Más juntos no se notan.
        const APART: f32 = 1.5;
        let mut points = Vec::new();
        for to in path {
            let from = self.at.unwrap_or(to);
            if self.at.is_some() && from.distance(to) < APART {
                continue;
            }
            if self.erasing {
                let steps = (from.distance(to) / 6.0).ceil().max(1.0) as usize;
                (1..=steps).for_each(|i| rub(room, sheet, from.lerp(to, i as f32 / steps as f32)));
                self.full = false;
            } else {
                points.push(sheet.point(to));
            }
            self.at = Some(to);
        }
        if !points.is_empty() {
            self.full = !room.draw(Piece { id: self.last, ink: self.ink, wide: self.wide, points });
        }
    }
}

/// Lee la pizarra propia, si está abierta.
fn mine<R>(room: &Room, read: impl Fn(&Board) -> R) -> Option<R> {
    let mut found = None;
    room.with_boards(|who, board| {
        if who.is_none() {
            found = Some(read(board));
        }
    });
    found
}

/// De un punto al segmento que va de `a` a `b`.
fn distance(at: egui::Pos2, a: egui::Pos2, b: egui::Pos2) -> f32 {
    let along = b - a;
    let part = if along == Vec2::ZERO { 0.0 } else { ((at - a).dot(along) / along.length_sq()).clamp(0.0, 1.0) };
    at.distance(a + along * part)
}

/// Borra los trazos que pasan por `at`.
fn rub(room: &Arc<Room>, sheet: Sheet, at: egui::Pos2) {
    const RADIUS: f32 = 9.0;
    let touched = mine(room, |board| {
        let near = |stroke: &&Piece| {
            let reach = RADIUS + WIDTHS[stroke.wide as usize % WIDTHS.len()].0 * sheet.scale().x / 2.0;
            let point = |i: usize| sheet.at(stroke.points[i]);
            let last = stroke.points.len() - 1;
            (0..last.max(1)).any(|i| distance(at, point(i), point(last.min(i + 1))) < reach)
        };
        board.strokes().iter().filter(near).map(|stroke| stroke.id).collect::<Vec<_>>()
    });
    if let Some(ids) = touched.filter(|ids| !ids.is_empty()) {
        room.erase(&ids);
    }
}

/// Una pizarra vacía, propia si `pen`, con su encabezado.
pub fn blank(ui: &mut Ui, room: &Arc<Room>, who: Option<EndpointId>, name: &str, pen: Option<&mut Pen>) {
    let pen = match pen {
        Some(pen) => {
            pen.tools(ui, room, Surface::Blank);
            Some(pen)
        }
        None => {
            row(ui, 32.0, |ui| _ = ui.add(Label::new(strong(format!("Pizarra de {name}"))).truncate()));
            None
        }
    };
    let area = ui.available_rect_before_wrap();
    let size = vec2(16.0, 9.0) * (area.width() / 16.0).min(area.height() / 9.0);
    let place = egui::Rect::from_center_size(area.center(), size);
    let response = ui.allocate_rect(place, if pen.is_some() { Sense::drag() } else { Sense::hover() });
    let label = if pen.is_some() { "Tu pizarra".into() } else { format!("Lo que dibuja {name}") };
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, &label));
    ui.painter().rect(place, CornerRadius::same(8), SHEET, Stroke::new(1.0, LINE), egui::StrokeKind::Outside);
    let sheet = Sheet::whole(place);
    if let Some(pen) = pen {
        pen.draw(ui, room, &response, sheet);
    }
    paint(room, who, ui, sheet);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_comes_back_to_the_same_place() {
        let place = egui::Rect::from_min_size(egui::pos2(300.0, 90.0), vec2(1280.0, 720.0));
        let near = egui::Rect::from_min_size(egui::pos2(0.25, 0.5), Vec2::splat(0.25));
        for sheet in [Sheet::whole(place), Sheet { place, visible: near }] {
            for at in [place.min, place.max, place.center(), egui::pos2(777.0, 555.0)] {
                assert!(sheet.at(sheet.point(at)).distance(at) < 0.05, "{at}");
            }
        }
        assert_eq!(Sheet::whole(place).point(egui::pos2(0.0, 5000.0)), (0, u16::MAX));
        let (a, b) = (egui::pos2(0.0, 0.0), egui::pos2(10.0, 0.0));
        assert_eq!([distance(egui::pos2(5.0, 3.0), a, b), distance(egui::pos2(14.0, 3.0), a, b), distance(b, a, a)], [3.0, 5.0, 10.0]);
    }
}
