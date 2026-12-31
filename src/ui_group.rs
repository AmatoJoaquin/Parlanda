//! Lo que se ve de un grupo permanente: sus salas, quiénes están en cada una y cómo se administra.

use super::*;

/// Cómo se llama la sala que ya existía antes de crear subgrupos.
pub const MAIN_NAME: &str = "General";

/// Cada cuánto se vuelve a preguntar quiénes están mientras el mouse sigue encima.
const FRESH: Duration = Duration::from_secs(10);

/// Lo que se supo de un grupo: quiénes están en cada sala, y si ya contestaron todas.
struct Found {
    rooms: Option<BTreeMap<u32, Seen>>,
    whole: bool,
    member: Membership,
}

/// Quiénes están conectados en los grupos guardados, sin entrar.
pub struct Glances {
    runtime: tokio::runtime::Handle,
    notify: Notify,
    net: Net,
    asking: HashMap<String, mpsc::Receiver<Found>>,
    known: HashMap<String, (Found, Instant)>,
}

impl Glances {
    pub fn new(runtime: tokio::runtime::Handle, notify: Notify, net: Net) -> Self {
        Self { runtime, notify, net, asking: HashMap::new(), known: HashMap::new() }
    }

    /// Pregunta si hace falta. Lo que se sabía sigue a la vista hasta que haya respuesta.
    pub fn ask(&mut self, mut member: Membership) {
        let fresh = self.known.get(&member.code).is_some_and(|(_, at)| at.elapsed() < FRESH);
        if fresh || self.asking.contains_key(&member.code) {
            return;
        }
        let (tx, answer) = mpsc::channel();
        self.asking.insert(member.code.clone(), answer);
        let (net, notify) = (self.net.clone(), self.notify.clone());
        self.runtime.spawn(async move {
            let tell = |rooms: Option<BTreeMap<u32, Seen>>, whole, member: &Membership| {
                let _ = tx.send(Found { rooms, whole, member: member.clone() });
                notify();
            };
            let rooms = look_group(net, &mut member, |rooms, member| tell(Some(rooms.clone()), false, member)).await;
            tell(rooms, true, &member);
        });
    }

    /// Lo que se aprendió de los grupos al preguntar.
    pub fn settle(&mut self) -> Vec<Membership> {
        let mut learned = Vec::new();
        self.asking.retain(|code, answer| {
            let Some(found) = answer.try_iter().last() else { return true };
            let whole = found.whole;
            // Mientras no contesten todas, lo que ya se sabía es mejor que media respuesta.
            if whole || self.known.get(code).is_none_or(|(old, _)| !old.whole) {
                learned.push(found.member.clone());
                self.known.insert(code.clone(), (found, Instant::now()));
            }
            !whole
        });
        learned
    }

    /// Un renglón por sala con gente.
    pub fn lines(&self, member: &Membership) -> Vec<String> {
        const LOOKING: &str = "Buscando quién está conectado…";
        let Some((Found { rooms, whole, .. }, _)) = self.known.get(&member.code) else { return vec![LOOKING.into()] };
        let Some(rooms) = rooms else {
            return vec!["No se pudo averiguar: revisa tu conexión a internet.".into()];
        };
        if !whole && rooms.values().all(|seen| seen.count() == 0) {
            return vec![LOOKING.into()];
        }
        let there = |id: u32| rooms.get(&id).filter(|seen| seen.count() > 0).map(people);
        let subgroups = member.subgroups();
        if subgroups.is_empty() {
            return vec![there(MAIN).map_or("No hay nadie conectado.".into(), |who| format!("Conectados: {who}"))];
        }
        let rooms = [(MAIN, MAIN_NAME.to_owned())].into_iter().chain(subgroups);
        let lines: Vec<_> = rooms.filter_map(|(id, name)| Some(format!("{name}: {}", there(id)?))).collect();
        if lines.is_empty() { vec!["No hay nadie conectado.".into()] } else { lines }
    }

    /// Cuántos hay conectados entre todas las salas, si ya se preguntó.
    pub fn count(&self, code: &str) -> Option<usize> {
        let rooms = self.known.get(code)?.0.rooms.as_ref()?;
        Some(rooms.values().map(Seen::count).sum())
    }

    /// Quiénes están en una sala, o por qué no se sabe.
    fn seen(&self, code: &str, id: u32) -> Result<Seen, &'static str> {
        let Some((found, _)) = self.known.get(code) else { return Err("Buscando quién está…") };
        let Some(rooms) = &found.rooms else { return Err("No se pudo averiguar: revisa tu conexión a internet.") };
        match rooms.get(&id) {
            Some(seen) => Ok(seen.clone()),
            None if found.whole => Ok(Seen::default()),
            None => Err("Buscando quién está…"),
        }
    }

    /// El grupo elegido en el inicio: quiénes están en cada sala. Devuelve a cuál entrar.
    pub fn detail(&mut self, ui: &mut Ui, name: &str, member: &Membership, ready: bool) -> Option<u32> {
        self.ask(member.clone());
        ui.ctx().request_repaint_after(FRESH);
        let mut go = None;
        let whole = member.capacity(MAIN);
        row(ui, 52.0, |ui| {
            let (place, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
            badge(ui.painter(), place, name, &member.code);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.add(Label::new(title(name, 20.0)).truncate());
                ui.label(weak(format!("{}, hasta {whole} personas", member.scope().name())));
            });
        });
        ui.add_space(18.0);
        let there = self.seen(&member.code, MAIN);
        let count = there.as_ref().map_or(0, Seen::count);
        ui.label(strong(if count > 0 { format!("Conectados: {count}") } else { "Conectados".into() }));
        ui.add_space(4.0);
        match there {
            Err(text) => drop(ui.label(weak(text))),
            Ok(seen) if seen.count() == 0 => drop(ui.label(weak("No hay nadie ahora. Puedes entrar y esperar."))),
            Ok(seen) if seen.names.is_empty() => drop(ui.label(people(&seen))),
            Ok(seen) => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for name in &seen.names {
                        let pill = Frame::new().fill(RAISED).corner_radius(CornerRadius::same(12));
                        pill.inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| ui.label(name));
                    }
                });
            }
        }
        ui.add_space(12.0);
        let full = count >= whole;
        let text = if full { "Está llena" } else { "Entrar" };
        if primary(ui, text, ready && !full, 140.0).clicked() {
            go = Some(MAIN);
        }
        let subgroups = member.subgroups();
        if !subgroups.is_empty() {
            ui.add_space(22.0);
            ui.label(strong("Subgrupos"));
            ui.add_space(4.0);
        }
        for (id, name) in subgroups {
            let seen = self.seen(&member.code, id);
            let count = seen.as_ref().map_or(0, Seen::count);
            let who = match &seen {
                Ok(seen) if count == 0 => people(seen).replace("nadie", "No hay nadie"),
                Ok(seen) => format!("{count} de {}: {}", member.capacity(id), people(seen)),
                Err(text) => (*text).to_owned(),
            };
            row(ui, 48.0, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let enabled = ready && count < member.capacity(id);
                    let button = ui.add_enabled(enabled, Button::new("Entrar").min_size(vec2(84.0, 34.0)));
                    button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, format!("Entrar a {name}")));
                    if button.clicked() {
                        go = Some(id);
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add_space(4.0);
                        ui.add(Label::new(&name).truncate());
                        ui.add(Label::new(RichText::new(&who).small().color(WEAK)).truncate()).on_hover_text(&who);
                    });
                });
            });
        }
        go
    }

    /// El globo que aparece al pasar el mouse por encima.
    pub fn hover(&mut self, response: Response, member: &Membership) -> Response {
        if response.hovered() || response.has_focus() {
            self.ask(member.clone());
            response.ctx.request_repaint_after(FRESH);
        }
        response.on_hover_ui(|ui| {
            ui.set_max_width(280.0);
            for line in self.lines(member) {
                ui.label(line);
            }
        })
    }
}

/// Cómo se reconoce un grupo: su inicial en un cuadrado, para no confundirlo con una persona. El color
/// sale del código, así dos con el mismo nombre no se ven iguales.
pub fn badge(painter: &egui::Painter, place: egui::Rect, name: &str, code: &str) {
    painter.rect_filled(place, CornerRadius::same((place.width() * 0.28) as u8), avatar_color(code));
    let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
    painter.text(place.center(), Align2::CENTER_CENTER, initial, semibold(place.width() * 0.46), BACK);
}

pub fn people(seen: &Seen) -> String {
    match (&seen.names[..], seen.unnamed) {
        ([], 0) => "nadie".into(),
        // Contesta alguien con una versión anterior, que no sabe decir quiénes son.
        ([], 1) => "1 persona que todavía no actualizó".into(),
        ([], n) => format!("{n} personas, sin nombres hasta que actualicen"),
        (names, _) => names.join(", "),
    }
}

/// Lo que se está escribiendo en el panel del grupo.
#[derive(Default)]
pub struct Manage {
    name: String,
    new: String,
    names: BTreeMap<u32, String>,
    /// El subgrupo que se pidió borrar y todavía no se confirmó.
    removing: Option<u32>,
    /// Se pidió cambiar el código y todavía no se confirmó.
    renewing: bool,
}

impl Session {
    fn open_manage(&mut self) {
        self.managing = Some(Manage { name: self.room.title(), ..Default::default() });
        self.choosing = None;
        self.settings = None;
        self.reading = false;
    }

    /// Las salas del grupo, debajo de las personas. Devuelve a cuál hay que pasar.
    pub fn rooms(&mut self, ui: &mut Ui) -> Option<u32> {
        let (Some(me), Some(here)) = (self.room.member(), self.room.group.as_ref().map(|group| group.here)) else {
            return None;
        };
        let subgroups = me.subgroups();
        let mut go = None;
        if !subgroups.is_empty() {
            ui.add_space(14.0);
            Frame::new().inner_margin(Margin::symmetric(8, 0)).show(ui, |ui| ui.label(strong("Salas del grupo")));
            ui.add_space(4.0);
            let around = self.room.around();
            for (id, name) in [(MAIN, MAIN_NAME.to_owned())].into_iter().chain(subgroups) {
                let seen = around.get(&id);
                let count = if id == here { self.room.members().len() + 1 } else { seen.map_or(0, Seen::count) };
                let who = match seen {
                    _ if id == here => "Estás aquí".into(),
                    Some(seen) if seen.count() > 0 => people(seen),
                    Some(_) => "No hay nadie".into(),
                    None => "Buscando quién está…".to_owned(),
                };
                let full = id != here && count >= me.capacity(id);
                let known = id == here || seen.is_some();
                let text = if known { format!("{count} de {}", me.capacity(id)) } else { "…".into() };
                let row = (RichText::new(&name), egui::Atom::grow(), RichText::new(text).small().color(WEAK));
                let button = Button::selectable(id == here, row).min_size(vec2(ui.available_width(), 34.0)).truncate();
                let button = if id == here { button.fill(ACCENT_BACK) } else { button };
                let response = ui.add_enabled(!full, button);
                let spoken = if id == here { format!("Sala {name}, estás aquí") } else { format!("Pasar a {name}") };
                response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, !full, &spoken));
                let response = response.on_hover_text(who).on_disabled_hover_text("Está llena: ya no entra nadie más.");
                if response.clicked() && id != here {
                    go = Some(id);
                }
            }
        }
        let text = if !me.has_admin() {
            "Este grupo no tiene admin"
        } else if me.i_am_admin() {
            "Administrar el grupo"
        } else if me.can_create() {
            "Crear un subgrupo"
        } else {
            return go;
        };
        ui.add_space(8.0);
        let open = self.managing.is_some();
        let color = if open { ACCENT } else { TEXT };
        let button = Button::new(RichText::new(text).small().color(color)).fill(if open { ACCENT_BACK } else { RAISED });
        if tight(ui, button, vec2(ui.available_width(), 34.0)).clicked() {
            if open { self.managing = None } else { self.open_manage() }
        }
        go
    }

    /// El panel del centro para crear subgrupos y administrar.
    pub fn manage(&mut self, ui: &mut Ui) {
        let (Some(manage), Some(me)) = (&mut self.managing, self.room.member()) else { return };
        let room = self.room.clone();
        let mut done = false;
        Panel::bottom("listo grupo")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { top: 12, ..Margin::ZERO }))
            .show(ui, |ui| {
                done = primary(ui, "Listo", true, 100.0).clicked() || ui.input(|i| i.key_pressed(Key::Escape));
            });
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(480.0));
            if !me.has_admin() {
                ui.label(title("Este grupo no tiene admin", 18.0));
                ui.add_space(4.0);
                ui.label(
                    "Se creó antes de que existieran. El admin crea subgrupos, le cambia el nombre al grupo, y puede \
                     sacar o silenciar gente.",
                );
                ui.label(weak("Queda como admin quien lo pida primero, y solo en el equipo donde lo pida."));
                ui.add_space(10.0);
                if primary(ui, "Ser el admin", true, 140.0).clicked() {
                    let name = room.title();
                    room.decide(|me| me.claim(&name));
                }
                return;
            }
            let admin = me.i_am_admin();
            if admin {
                ui.label(title("Administrar el grupo", 18.0));
                let (scope, whole) = (me.scope().name(), me.capacity(MAIN));
                ui.label(weak(format!("{scope}, hasta {whole} personas. Se elige al crearlo y no cambia.")));
                ui.add_space(6.0);
                let label = ui.label(strong("Nombre del grupo"));
                row(ui, 40.0, |ui| {
                    let changed = manage.name.trim() != room.title() && !manage.name.trim().is_empty();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let save = primary(ui, "Guardar", changed, 100.0).clicked();
                        let edit = field(ui, &mut manage.name, "Nombre del grupo", MAX_NAME, true).labelled_by(label.id);
                        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if changed && (save || enter) {
                            room.decide(|me| me.rename(&manage.name));
                        }
                    });
                });
                ui.add_space(22.0);
            }

            ui.label(title("Subgrupos", 18.0));
            let most = me.capacity(MAIN + 1);
            ui.label(weak(format!(
                "Salas aparte dentro del grupo, de hasta {most} personas cada una. Todos los ven y pueden pasarse."
            )));
            ui.add_space(6.0);
            if admin {
                for (id, name) in me.subgroups() {
                    if manage.removing == Some(id) {
                        row(ui, 40.0, |ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button("Cancelar").clicked() {
                                    manage.removing = None;
                                }
                                let sure = Button::new(RichText::new("Borrar").color(DANGER)).fill(DANGER_BACK);
                                if ui.add(sure).clicked() {
                                    manage.removing = None;
                                    room.decide(|me| me.remove_subgroup(id));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let text = format!("¿Borrar {name}? Quien esté ahí pasa a {MAIN_NAME}.");
                                    ui.add(Label::new(text).truncate());
                                });
                            });
                        });
                        continue;
                    }
                    row(ui, 40.0, |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let hint = format!("Borrar {name}");
                            if icon_button(ui, icon::REMOVE, &hint, &hint, 32.0).clicked() {
                                manage.removing = Some(id);
                            }
                            let text = manage.names.entry(id).or_insert_with(|| name.clone());
                            let edit = field(ui, text, "Nombre del subgrupo", MAX_NAME, true);
                            edit.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, format!("Nombre de {name}")));
                            if edit.lost_focus() && !text.trim().is_empty() && text.trim() != name {
                                room.decide(|me| me.rename_subgroup(id, text));
                            }
                            if !edit.has_focus() {
                                manage.names.remove(&id);
                            }
                        });
                    });
                }
            }
            row(ui, 40.0, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready = me.can_create() && !manage.new.trim().is_empty();
                    let create = primary(ui, "Crear", ready, 100.0).clicked();
                    let hint = if me.can_create() { "Nombre del subgrupo nuevo" } else { "Ya hay 20, el máximo" };
                    let edit = field(ui, &mut manage.new, hint, MAX_NAME, me.can_create());
                    edit.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, "Nombre del subgrupo nuevo"));
                    if ready && (create || (edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))) {
                        room.decide(|me| me.create_subgroup(&manage.new));
                        manage.new.clear();
                    }
                });
            });
            if !admin {
                return;
            }
            ui.add_space(6.0);
            let mut open = me.is_open();
            ui.label(strong("Quién puede crearlos"));
            ui.horizontal(|ui| {
                ui.radio_value(&mut open, false, "Solo los admins");
                ui.radio_value(&mut open, true, "Cualquiera del grupo");
            });
            if open != me.is_open() {
                room.decide(|me| me.set_open(open));
            }

            ui.add_space(22.0);
            ui.label(title("Admins", 18.0));
            let founder = me.is_founder(&me.me());
            ui.label(weak(if founder {
                "Tú fundaste el grupo. Para nombrar a otro, tócalo en la lista de personas."
            } else {
                "Te nombró quien fundó el grupo, que es quien puede cambiarlos."
            }));
            for one in me.admins() {
                named(ui, &one.name, founder.then_some("Quitar"), || {
                    room.decide(|me| me.set_admin(one.key, &one.name, false));
                });
            }

            if founder {
                ui.add_space(22.0);
                ui.label(title("Código del grupo", 18.0));
                ui.label(weak(
                    "Quien tiene el código puede volver a entrar aunque lo hayas sacado. Al cambiarlo, el anterior deja \
                     de servir para llegar a ustedes.",
                ));
                ui.add_space(6.0);
                if manage.renewing {
                    let (follow, stay): (Vec<_>, Vec<_>) = room.members().into_iter().partition(|m| m.follows);
                    let names = |list: Vec<Member>| list.into_iter().map(|m| m.name).collect::<Vec<_>>().join(", ");
                    if !follow.is_empty() {
                        ui.label(format!("Pasan contigo: {}. Si alguno no debería, sácalo antes.", names(follow)));
                    }
                    if !stay.is_empty() {
                        ui.label(format!("No pueden pasar solos: {}.", names(stay)));
                    }
                    ui.label("A quien no esté ahora en esta sala tendrás que darle el código nuevo.");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let sure = Button::new(RichText::new("Sí, cambiarlo").color(DANGER)).fill(DANGER_BACK);
                        if ui.add(sure).clicked() {
                            manage.renewing = false;
                            room.renew();
                        }
                        if ui.button("Cancelar").clicked() {
                            manage.renewing = false;
                        }
                    });
                } else if ui.button("Cambiar el código").clicked() {
                    manage.renewing = true;
                }
            }

            let expelled = me.expelled();
            if !expelled.is_empty() {
                ui.add_space(22.0);
                ui.label(title("Personas que sacaron", 18.0));
                for one in expelled {
                    named(ui, &one.name, Some("Dejar volver"), || {
                        room.decide(|me| me.set_expelled(one.key, &one.name, false));
                    });
                }
            }
        });
        if done {
            self.managing = None;
        }
    }

    /// Lo que un admin puede hacer con alguien.
    pub fn admin_actions(&mut self, ui: &mut Ui, member: &Member) {
        let Some(me) = self.room.member().filter(|me| me.i_am_admin()) else { return };
        ui.add_space(4.0);
        let Some(card) = member.card else {
            ui.label(RichText::new("Con su versión no se lo puede administrar: tiene que actualizar.").small().color(WEAK));
            return;
        };
        let size = vec2(ui.available_width(), 32.0);
        let act = |ui: &mut Ui, text: &str, danger: bool, hint: &str| {
            let mut button = Button::new(RichText::new(text).small().color(if danger { DANGER } else { TEXT }));
            if danger {
                button = button.fill(DANGER_BACK);
            }
            let response = tight(ui, button, size);
            response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("{text}: {}", member.name)));
            response.on_hover_text(hint).clicked()
        };
        let name = member.name.as_str();
        if member.hand.is_some() && act(ui, "Bajar la mano", false, "Se la baja cuando ya habló.") {
            self.room.lower_hand(member.id);
        }
        if me.is_founder(&me.me()) {
            let on = me.is_admin(&card);
            let text = if on { "Quitarle el admin" } else { "Nombrar admin" };
            if act(ui, text, false, "Un admin crea subgrupos, y puede sacar o silenciar gente.") {
                self.room.decide(|me| me.set_admin(card, name, !on));
            }
        }
        if me.is_admin(&card) {
            return; // A otro admin no se lo saca ni se lo silencia.
        }
        let muted = me.is_muted(&card);
        let text = if muted { "Devolverle la voz" } else { "Silenciar para todos" };
        if act(ui, text, false, "Nadie lo oye en el grupo, tampoco en privado, hasta que un admin le devuelva la voz.") {
            self.room.decide(|me| me.set_muted(card, name, !muted));
        }
        let sure = self.expelling == Some(member.id);
        let text = if sure { "Sí, sacar del grupo" } else { "Sacar del grupo" };
        if act(ui, text, sure, "No podrá volver a entrar hasta que un admin lo deje.") {
            if sure {
                self.room.decide(|me| me.set_expelled(card, name, true));
            }
            self.expelling = (!sure).then_some(member.id);
        }
    }
}

/// Un nombre con un botón al lado.
fn named(ui: &mut Ui, name: &str, action: Option<&str>, act: impl FnOnce()) {
    row(ui, 36.0, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some(text) = action {
                let button = ui.button(text);
                button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("{text}: {name}")));
                if button.clicked() {
                    act();
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(Label::new(name).truncate()));
        });
    });
}
