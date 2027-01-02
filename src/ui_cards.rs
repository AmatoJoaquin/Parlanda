//! Las tarjetas del centro: quiénes están, con su cámara o su foto. Y el vidrio de toda la ventana.
//!
//! El fondo ya es difuso, así que un panel translúcido encima se ve igual que uno esmerilado sin
//! desenfocar nada en cada cuadro.

use super::*;

/// Sobre un video, que puede ser de cualquier color.
pub const SMOKE: Color32 = Color32::from_rgba_unmultiplied_const(0x12, 0x13, 0x17, 0xCC);
const GAP: f32 = 10.0;

/// Las luces del fondo: dónde, de qué tamaño y qué suman, en fracciones de la ventana. Cada ámbito
/// tiene las suyas, para saber de un vistazo dónde se está.
fn lights(scope: Scope) -> [(f32, f32, f32, [f32; 3]); 2] {
    let (above, below) = match scope {
        Scope::Gaming => ([38.0, 19.0, 4.0], [0.0, 34.0, 50.0]),
        Scope::Education => ([6.0, 26.0, 60.0], [4.0, 18.0, 46.0]),
        Scope::Calls => ([4.0, 36.0, 24.0], [0.0, 34.0, 38.0]),
    };
    [(0.0, 0.0, 0.6, above), (1.0, 1.0, 0.8, below)]
}

/// El fondo de la ventana: una malla de pocos colores que la GPU mezcla sola.
pub fn backdrop(ui: &Ui, scope: Scope) {
    let lights = lights(scope);
    // Pocas celdas: con muchas, el redondeo de cada color las deja a la vista.
    const CELLS: u32 = 12;
    let area = ui.ctx().content_rect();
    let mut mesh = egui::Mesh::default();
    for y in 0..=CELLS {
        for x in 0..=CELLS {
            let at = vec2(x as f32, y as f32) / CELLS as f32;
            let mut color = [14.0, 15.0, 20.0];
            for (cx, cy, reach, light) in lights {
                let far = (at - vec2(cx, cy)).length_sq() / (reach * reach);
                (0..3).for_each(|i| color[i] += light[i] * (-far).exp());
            }
            let [r, g, b] = color.map(|c| c.round() as u8);
            mesh.colored_vertex(area.min + at * area.size(), Color32::from_rgb(r, g, b));
            if x < CELLS && y < CELLS {
                let i = y * (CELLS + 1) + x;
                mesh.add_triangle(i, i + 1, i + CELLS + 1);
                mesh.add_triangle(i + 1, i + CELLS + 1, i + CELLS + 2);
            }
        }
    }
    ui.painter().add(mesh);
}

/// Un panel de vidrio, separado de los bordes por `outer`.
pub fn glass(inner: Margin, outer: Margin) -> Frame {
    let edge = Stroke::new(1.0, LINE);
    Frame::new().fill(SIDE).stroke(edge).corner_radius(CornerRadius::same(ROUND)).inner_margin(inner).outer_margin(outer)
}

/// Guarda el lugar del reflejo de un panel, que va debajo de lo que tenga adentro.
pub fn reflection(ui: &Ui) -> egui::layers::ShapeIdx {
    ui.painter().add(egui::Shape::Noop)
}

/// La luz que recibe un panel desde arriba: un reflejo que se apaga y el canto encendido. `place` es
/// lo que ocupa el panel con su margen.
pub fn shine(ui: &Ui, reflection: egui::layers::ShapeIdx, place: egui::Rect, outer: Margin) {
    let edge = place - outer;
    let round = ROUND as f32;
    // Renglones de izquierda a derecha: alto, cuánto entra para seguir la esquina, y luz.
    let corner = (0..=5).map(|i| {
        let turn = i as f32 / 5.0 * std::f32::consts::FRAC_PI_2;
        (1.0 + (round - 1.0) * (1.0 - turn.cos()), 1.0 + (round - 1.0) * (1.0 - turn.sin()), 0x14 - i)
    });
    let rows = corner.chain([(72.0_f32.min(edge.height()), 1.0, 0)]);
    let mut soft = egui::Mesh::default();
    for (i, (down, inset, amount)) in rows.enumerate() {
        soft.colored_vertex(egui::pos2(edge.left() + inset, edge.top() + down), light(amount));
        soft.colored_vertex(egui::pos2(edge.right() - inset, edge.top() + down), light(amount));
        if i > 0 {
            let at = i as u32 * 2;
            soft.add_triangle(at - 2, at - 1, at);
            soft.add_triangle(at - 1, at, at + 1);
        }
    }
    ui.painter().set(reflection, soft);

    let (left, right) = (edge.left() + round, edge.right() - round);
    let mut rim = egui::Mesh::default();
    for (x, amount) in [(left, 0x20), (left + (right - left) * 0.3, 0x80), (right, 0x20)] {
        rim.colored_vertex(egui::pos2(x, edge.top()), light(amount));
        rim.colored_vertex(egui::pos2(x, edge.top() + 1.0), light(amount));
    }
    for i in [0, 2] {
        rim.add_triangle(i, i + 1, i + 2);
        rim.add_triangle(i + 1, i + 2, i + 3);
    }
    ui.painter().add(rim);
}

/// Una persona en el centro.
pub struct Card {
    /// `None` es uno mismo.
    pub who: Option<EndpointId>,
    pub name: String,
    pub photo: Photo,
    /// Su cámara, si se está viendo.
    pub feed: Option<Feed>,
    pub speaking: bool,
    pub muted: bool,
    pub lost: bool,
    pub admin: bool,
    /// Tiene la mano levantada.
    pub hand: bool,
}

/// Dónde va cada cosa: las pantallas y las tarjetas. Una pantalla manda, y las cámaras pasan a una
/// tira al costado, o abajo si la ventana es más alta que ancha.
pub fn stage(area: egui::Rect, screens: usize, cards: usize) -> (Vec<egui::Rect>, Vec<egui::Rect>) {
    if screens == 0 {
        return (Vec::new(), grid(area, cards));
    }
    if cards == 0 {
        return (tiles(area, screens), Vec::new());
    }
    /// Más angosta no se distingue una cara: pasa a dos filas.
    const NARROW: f32 = 68.0;
    let split = |lines: usize| cards.div_ceil(lines);
    let share = |total: f32, parts: usize| (total - GAP * (parts - 1) as f32) / parts as f32;
    if area.width() > area.height() * 1.25 {
        let width = |lines| {
            let wanted = (area.width() * 0.22).clamp(120.0, 260.0) / lines as f32;
            wanted.max(NARROW).min(share(area.height(), split(lines)) * 16.0 / 9.0)
        };
        let lines = if width(1) < NARROW && cards > 1 { 2 } else { 1 };
        let taken = (width(lines) + GAP) * lines as f32;
        let (main, strip) = area.split_left_right_at_x(area.right() - taken);
        (tiles(main, screens), grid_of(strip.with_min_x(strip.left() + GAP), cards, lines))
    } else {
        let height = |lines| {
            let wanted = (area.height() * 0.22).clamp(68.0, 150.0) / lines as f32;
            wanted.max(NARROW * 9.0 / 16.0).min(share(area.width(), split(lines)) * 9.0 / 16.0)
        };
        let lines = if height(1) * 16.0 / 9.0 < NARROW && cards > 1 { 2 } else { 1 };
        let taken = (height(lines) + GAP) * lines as f32;
        let (main, strip) = area.split_top_bottom_at_y(area.bottom() - taken);
        (tiles(main, screens), grid_of(strip.with_min_y(strip.top() + GAP), cards, split(lines)))
    }
}

/// Tarjetas de 16:9, lo más grandes posible y centradas.
fn grid(area: egui::Rect, count: usize) -> Vec<egui::Rect> {
    if count == 0 {
        return Vec::new();
    }
    let best = (1..=count).max_by(|a, b| card_width(area, count, *a).total_cmp(&card_width(area, count, *b)));
    grid_of(area, count, best.unwrap_or(1))
}

fn card_width(area: egui::Rect, count: usize, columns: usize) -> f32 {
    let share = |total: f32, parts: usize| (total - GAP * (parts - 1) as f32) / parts as f32;
    share(area.width(), columns).min(share(area.height(), count.div_ceil(columns)) * 16.0 / 9.0).max(1.0)
}

fn grid_of(area: egui::Rect, count: usize, columns: usize) -> Vec<egui::Rect> {
    let width = card_width(area, count, columns);
    let size = vec2(width, width * 9.0 / 16.0);
    let step = size + Vec2::splat(GAP);
    let rows = count.div_ceil(columns);
    let top = area.center().y - (step.y * rows as f32 - GAP) / 2.0;
    (0..count)
        .map(|i| {
            let (row, column) = (i / columns, i % columns);
            let here = (count - row * columns).min(columns); // La última fila queda centrada.
            let left = area.center().x - (step.x * here as f32 - GAP) / 2.0;
            egui::Rect::from_min_size(egui::pos2(left + step.x * column as f32, top + step.y * row as f32), size)
        })
        .collect()
}

/// La parte de una imagen que llena `area` sin deformarse, en fracciones. Una vertical, como la de un
/// celular parado, perdería la cara: esa entra completa y el lugar que ocupa va en el segundo valor.
fn cover(size: Vec2, area: egui::Rect) -> (egui::Rect, egui::Rect) {
    let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    if size.x < size.y {
        let scale = (area.width() / size.x).min(area.height() / size.y);
        return (whole, egui::Rect::from_center_size(area.center(), size * scale));
    }
    let scale = (area.width() / size.x).max(area.height() / size.y);
    (egui::Rect::from_center_size(egui::pos2(0.5, 0.5), area.size() / (size * scale)), area)
}

/// Una tarjeta. Los botones aparecen al acercar el mouse, o al llegar a ellos con el teclado.
pub fn card(
    ui: &mut Ui,
    card: &Card,
    screen: Option<&stream::Screen>,
    picture: Option<(TextureId, Size)>,
    faces: &mut Faces,
) -> Option<Action> {
    let place = ui.max_rect();
    let round = CornerRadius::same(ROUND);
    let own = card.who.is_none();
    let response = ui.allocate_rect(place, Sense::click());
    let up = if card.hand { ", con la mano levantada" } else { "" };
    let label = match (own, card.feed) {
        (true, Some(_)) => "Tu cámara".into(),
        (true, None) => "Tú, sin cámara".into(),
        (false, Some(_)) => format!("Cámara de {}", card.name),
        (false, None) => format!("{}, sin cámara", card.name),
    };
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, format!("{label}{up}")));

    // En la tira de una ventana chica el nombre taparía la cara: ahí se ve al pasar el mouse.
    let tiny = place.height() < 56.0;
    // En una clase grande las tarjetas son bajas, y el nombre se achica con ellas.
    let (inset, pad) = if place.height() < 100.0 { (4.0, vec2(6.0, 2.0)) } else { (8.0, vec2(8.0, 4.0)) };
    let tag = ui.fonts_mut(|fonts| fonts.row_height(&semibold(13.0))) + pad.y * 2.0;
    let painter = ui.painter_at(place);
    painter.rect_filled(place, round, if card.feed.is_some() { FIELD } else { SIDE });
    match (card.feed, picture) {
        (Some(_), Some((texture, (width, height)))) => {
            let (mut part, at) = cover(vec2(width as f32, height as f32), place);
            if own {
                std::mem::swap(&mut part.min.x, &mut part.max.x); // Uno se reconoce en un espejo.
            }
            let shape = egui::epaint::RectShape::filled(at, round, Color32::WHITE);
            painter.add(shape.with_texture(texture, part));
        }
        (Some(_), None) => {
            let failed = screen.is_some_and(|screen| screen.failed.load(Relaxed));
            let text = if failed { "No se puede mostrar" } else { "Esperando la imagen…" };
            painter.text(place.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), WEAK);
        }
        (None, _) => {
            // Pocos tamaños: cada uno guarda su propia copia de la foto.
            let free = place.height() - if tiny { 0.0 } else { inset + tag };
            let radius = [72.0, 48.0, 32.0, 20.0, 14.0].into_iter().find(|r| r * 2.6 < place.height() && r * 2.0 + 8.0 <= free);
            let radius = radius.unwrap_or(12.0);
            let photo = faces.get(ui.ctx(), card.who, &card.photo, radius);
            // En el centro, salvo que el nombre, que va abajo, la tape: ahí va en el medio de lo que queda.
            let half = if radius + 4.0 <= free - place.height() / 2.0 { place.height() / 2.0 } else { free / 2.0 };
            let center = egui::pos2(place.center().x, place.top() + half);
            avatar(&painter, center, radius, &card.name, photo);
        }
    }

    let name = match () {
        _ if card.lost => format!("{}: reconectando…", card.name),
        _ if own => "Tú".into(),
        _ => card.name.clone(),
    };
    let response = if tiny { response.on_hover_text(&name) } else { response };
    let mut text = egui::text::LayoutJob::default();
    let format = |size, color| egui::TextFormat { valign: Align::Center, ..egui::TextFormat::simple(size, color) };
    if card.muted {
        text.append(icon::MIC_OFF, 0.0, format(FontId::proportional(12.0), if own { DANGER } else { WEAK }));
    }
    text.append(&name, if card.muted { 5.0 } else { 0.0 }, format(semibold(13.0), if card.lost { ACCENT } else { TEXT }));
    text.wrap = egui::text::TextWrapping::truncate_at_width(place.width() - (inset + pad.x) * 2.0);
    let text = painter.layout_job(text);
    let back = text.size() + pad * 2.0;
    let back = egui::Rect::from_min_size(place.left_bottom() + vec2(inset, -inset - back.y), back);
    if !tiny {
        painter.rect_filled(back, CornerRadius::same(8), SMOKE);
        painter.galley(back.min + pad, text, TEXT);
    }
    let edge = if card.speaking { Stroke::new(2.5, LIVE) } else { Stroke::new(1.0, LINE) };
    painter.rect_stroke(place, round, edge, egui::StrokeKind::Inside);
    if card.hand {
        let radius = (place.height() * 0.13).clamp(8.0, 16.0);
        let at = place.left_top() + Vec2::splat(radius + 5.0);
        painter.circle_filled(at, radius, ACCENT);
        painter.text(at, Align2::CENTER_CENTER, icon::HAND, FontId::proportional(radius * 1.25), ON_ACCENT);
    }

    let mut action = None;
    if card.feed.is_some() {
        let key = ui.id().with("con foco");
        let focused = ui.data(|data| data.get_temp::<bool>(key)).unwrap_or_default();
        let size = if place.width() < 170.0 { 26.0 } else { 32.0 };
        let corner = egui::Rect::from_min_size(place.right_top() + vec2(-size * 2.0 - 14.0, 8.0), vec2(size * 2.0 + 6.0, size));
        let layout = Layout::right_to_left(Align::Center);
        let has_focus = ui.scope_builder(egui::UiBuilder::new().max_rect(corner).layout(layout), |ui| {
            if !focused && !ui.rect_contains_pointer(place) {
                ui.set_opacity(0.0);
            }
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.visuals_mut().widgets.inactive.weak_bg_fill = SMOKE;
            ui.visuals_mut().widgets.hovered.weak_bg_fill = SOLID;
            let close = if own { "Ocultar tu cámara".into() } else { format!("Dejar de ver la cámara de {}", card.name) };
            let close = icon_button(ui, icon::REMOVE, &close, &close, size);
            if close.clicked() {
                action = Some(Action::Close);
            }
            let full = picture.is_some().then(|| {
                let name = if own { "Tu cámara en pantalla completa".into() } else { format!("Pantalla completa: cámara de {}", card.name) };
                icon_button(ui, icon::FULL, &name, "Pantalla completa, también con doble clic", size)
            });
            if full.as_ref().is_some_and(Response::clicked) {
                action = Some(Action::Full);
            }
            close.has_focus() || full.is_some_and(|full| full.has_focus())
        });
        if has_focus.inner != focused {
            ui.data_mut(|data| data.insert_temp(key, has_focus.inner));
            ui.ctx().request_repaint();
        }
        if response.double_clicked() && picture.is_some() {
            action = Some(Action::Full);
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_fits_without_overlapping() {
        for size in [vec2(440.0, 380.0), vec2(700.0, 560.0), vec2(300.0, 700.0), vec2(2200.0, 1200.0)] {
            let area = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), size);
            for (screens, cards) in (0..=5).flat_map(|s| (0..=10).chain([25, 50]).map(move |c| (s, c)).filter(|(s, c)| *s == 0 || *c <= 10)) {
                let (a, b) = stage(area, screens, cards);
                assert_eq!((a.len(), b.len()), (screens, cards));
                let all: Vec<_> = a.into_iter().chain(b).collect();
                for (i, place) in all.iter().enumerate() {
                    let context = format!("{screens} pantallas y {cards} tarjetas en {size}: {place}");
                    assert!(area.expand(0.5).contains_rect(*place) && place.width() > 30.0, "{context}");
                    assert!(all[..i].iter().all(|other| !other.shrink(0.5).intersects(*place)), "{context}");
                }
            }
        }
    }

    #[test]
    fn a_camera_fills_its_card_and_a_tall_one_is_not_cut() {
        let area = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(160.0, 90.0));
        let (part, place) = cover(vec2(640.0, 480.0), area);
        assert_eq!(place, area);
        assert!(part.width() == 1.0 && (part.height() - 0.75).abs() < 0.001, "{part}");
        let (part, place) = cover(vec2(720.0, 1280.0), area);
        assert!(part.size() == Vec2::splat(1.0) && place.height() == 90.0 && place.width() < 51.0, "{place}");
    }
}
