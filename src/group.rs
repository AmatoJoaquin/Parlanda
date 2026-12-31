//! Quién administra un grupo permanente y qué decidió, sin cuentas ni servidor.
//!
//! Cada equipo tiene una clave propia en cada grupo. Lo que decide un admin va firmado con la
//! suya y se copia de un miembro a otro, así que da igual quién lo traiga: si la firma no es de un
//! admin, no vale. Entre dos decisiones sobre lo mismo gana la más nueva.

use std::time::{SystemTime, UNIX_EPOCH};

use iroh::{EndpointId, PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{
    code,
    net::{MAX_MEMBERS, MAX_NAME, MAX_PEOPLE, clean},
};

/// El que ya existía antes de crear ninguno. Es donde entran las versiones que no los conocen.
pub const MAIN: u32 = 0;
pub const MAX_SUBGROUPS: usize = 20;
/// Topes de lo que se acepta de otro equipo. Todo junto tiene que entrar en un mensaje.
const MAX_RECORDS: usize = 100;
const MAX_LISTED: usize = 50;
/// Cuánto se recuerda que un subgrupo se borró, para que no lo reviva quien no se enteró.
/// Cuánto puede adelantar el reloj de otro equipo. Algo firmado con una fecha lejana ganaría siempre, y
/// nadie podría volver a cambiarlo. Con el reloj propio más corrido que esto tampoco hay internet.
const AHEAD: u64 = 24 * 60 * 60;
// shortcut: vuelve a aparecer si alguien pasa más de este tiempo sin conectarse; se borra otra vez
const REMEMBER_GONE: u64 = 90 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signed<T> {
    by: PublicKey,
    /// Segundos desde 1970, y siempre mayor que el de lo que reemplaza.
    at: u64,
    value: T,
    signature: Signature,
}

/// Cada documento se firma con su tipo: una firma no sirve para otra cosa.
pub trait Document: Serialize {
    const KIND: &str;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub key: PublicKey,
    pub name: String,
}

/// Lo firma quien fundó el grupo: a quiénes nombró admin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Charter {
    /// Desde cuándo lo administra.
    since: u64,
    admins: Vec<Listed>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Rules {
    name: String,
    /// Cualquiera puede crear subgrupos.
    open: bool,
    expelled: Vec<Listed>,
    muted: Vec<Listed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Subgroup {
    id: u32,
    name: String,
    gone: bool,
}

impl Document for Charter {
    const KIND: &str = "admins";
}
impl Document for Rules {
    const KIND: &str = "reglas";
}
impl Document for Subgroup {
    const KIND: &str = "subgrupo";
}

/// Para qué es un grupo: de eso salen cuántos entran y cómo se ve. Lo firma quien lo funda y no cambia,
/// así nunca hay que sacar a nadie porque el grupo se achicó.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    #[default]
    Gaming,
    Education,
    Calls,
}

impl Scope {
    pub const ALL: [Self; 3] = [Self::Gaming, Self::Education, Self::Calls];

    /// Cuántos entran en la sala principal.
    pub fn capacity(self) -> usize {
        match self {
            Self::Gaming => 10,
            Self::Education => MAX_PEOPLE,
            Self::Calls => 5,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Gaming => "Gaming",
            Self::Education => "Educación",
            Self::Calls => "Llamadas privadas",
        }
    }
}

impl Document for Scope {
    const KIND: &str = "ambito";
}

/// Todo lo firmado que se sabe de un grupo.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Book {
    charter: Option<Signed<Charter>>,
    rules: Option<Signed<Rules>>,
    subgroups: Vec<Signed<Subgroup>>,
}

/// Quién soy en un grupo y qué sé de él.
#[derive(Clone, Serialize, Deserialize)]
pub struct Membership {
    pub code: String,
    key: SecretKey,
    /// En qué subgrupo se está.
    #[serde(default)]
    pub here: u32,
    #[serde(default)]
    book: Book,
    /// Aparte de `Book`, que las versiones anteriores leen entero. `None` es Gaming: los grupos de antes
    /// y los que esas versiones todavía pueden usar.
    #[serde(default)]
    scope: Option<Signed<Scope>>,
}

impl<T: Document> Signed<T> {
    fn new(key: &SecretKey, group: &str, at: u64, value: T) -> Self {
        let signature = key.sign(&Self::text(group, at, &value));
        Self { by: key.public(), at, value, signature }
    }

    /// Lleva el código para que una firma de un grupo no sirva en otro.
    fn text(group: &str, at: u64, value: &T) -> Vec<u8> {
        postcard::to_stdvec(&("dslite grupo v1", T::KIND, group, at, value)).expect("siempre se puede escribir")
    }

    fn is_valid(&self, group: &str) -> bool {
        self.at <= now() + AHEAD && self.by.verify(&Self::text(group, self.at, &self.value), &self.signature).is_ok()
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn find<'a>(list: &'a [Listed], key: &PublicKey) -> Option<&'a Listed> {
    list.iter().find(|one| one.key == *key)
}

/// Pone o saca a alguien de una lista.
fn list(list: &mut Vec<Listed>, key: PublicKey, name: &str, on: bool) {
    list.retain(|one| one.key != key);
    if on {
        if list.len() >= MAX_LISTED {
            list.remove(0);
        }
        list.push(Listed { key, name: clean(name, MAX_NAME) });
    }
}

impl From<String> for Membership {
    /// Un grupo del que todavía no se sabe nada más que el código.
    fn from(code: String) -> Self {
        Self { code, key: SecretKey::generate(), here: MAIN, book: Book::default(), scope: None }
    }
}

impl Membership {
    /// Un grupo nuevo, administrado por quien lo crea.
    pub fn found(name: &str, scope: Scope) -> Self {
        let key = SecretKey::generate();
        let code = code::of_founder(&key.public());
        let scope = (scope != Scope::Gaming).then(|| Signed::new(&key, &code, now(), scope));
        let mut group = Self { code, key, here: MAIN, book: Book::default(), scope };
        group.claim(name);
        group
    }

    /// El mismo grupo con otro código, para dejar afuera a quien tenía el anterior. Solo lo hace quien lo
    /// fundó, que en el nuevo queda como admin sin que nadie se lo pueda disputar.
    pub fn renewed(&self) -> Option<Self> {
        if !self.is_founder(&self.me()) {
            return None;
        }
        let mut new = Self::found(self.name().unwrap_or_default(), self.scope());
        let old = self.rules().cloned().unwrap_or_default();
        new.change_rules(|rules| *rules = old);
        for one in self.admins() {
            new.set_admin(one.key, &one.name, true);
        }
        for (id, name) in self.subgroups() {
            new.book.subgroups.push(Signed::new(&new.key, &new.code, now(), Subgroup { id, name, gone: false }));
        }
        Some(new)
    }

    /// La misma persona en el grupo que reemplaza a este.
    pub fn moved_to(&self, code: String, scope: Option<Signed<Scope>>) -> Self {
        let mut new = Self { code, key: self.key.clone(), here: MAIN, book: Book::default(), scope: None };
        new.learn_scope(scope);
        new
    }

    pub fn scope(&self) -> Scope {
        self.scope.as_ref().map_or_else(Scope::default, |scope| scope.value)
    }

    /// Lo que se le muestra a quien llega, que solo tiene el código.
    pub fn signed_scope(&self) -> Option<Signed<Scope>> {
        self.scope.clone()
    }

    /// Solo vale si lo firmó quien fundó el grupo, y eso lo dice el código.
    pub fn learn_scope(&mut self, scope: Option<Signed<Scope>>) {
        let true_one = |scope: &Signed<Scope>| code::of_founder(&scope.by) == self.code && scope.is_valid(&self.code);
        if self.scope.is_none() {
            self.scope = scope.filter(true_one);
        }
    }

    /// Cuántos entran en la sala `id`.
    pub fn capacity(&self, id: u32) -> usize {
        let whole = self.scope().capacity();
        if id == MAIN { whole } else { whole.min(MAX_MEMBERS) }
    }

    pub fn me(&self) -> PublicKey {
        self.key.public()
    }

    pub fn book(&self) -> Book {
        self.book.clone()
    }

    /// El código con el que se encuentran los de la sala `id`.
    pub fn room_code(&self, id: u32) -> String {
        if id == MAIN { self.code.clone() } else { code::of_subgroup(&self.code, id) }
    }

    /// Demuestra que el equipo `id` es de quien tiene esta clave en el grupo.
    pub fn card(&self, id: EndpointId) -> (PublicKey, Signature) {
        (self.me(), self.key.sign(&Self::card_text(&self.code, id)))
    }

    pub fn is_card_of(&self, id: EndpointId, (key, signature): &(PublicKey, Signature)) -> bool {
        key.verify(&Self::card_text(&self.code, id), signature).is_ok()
    }

    fn card_text(code: &str, id: EndpointId) -> Vec<u8> {
        [b"dslite soy v1", code.as_bytes(), id.as_bytes()].concat()
    }

    // --- Qué se sabe ---

    pub fn has_admin(&self) -> bool {
        self.book.charter.is_some()
    }

    pub fn is_founder(&self, key: &PublicKey) -> bool {
        self.book.charter.as_ref().is_some_and(|charter| charter.by == *key)
    }

    pub fn is_admin(&self, key: &PublicKey) -> bool {
        self.book.is_admin(key)
    }

    pub fn i_am_admin(&self) -> bool {
        self.is_admin(&self.me())
    }

    fn rules(&self) -> Option<&Rules> {
        self.book.rules.as_ref().map(|rules| &rules.value)
    }

    /// El nombre que le puso un admin.
    pub fn name(&self) -> Option<&str> {
        self.rules().map(|rules| rules.name.as_str()).filter(|name| !name.is_empty())
    }

    pub fn is_open(&self) -> bool {
        self.book.is_open()
    }

    pub fn can_create(&self) -> bool {
        (self.i_am_admin() || self.is_open()) && self.subgroups().len() < MAX_SUBGROUPS
    }

    /// A un admin no lo puede sacar ni silenciar otro: primero hay que quitarle el puesto.
    pub fn is_expelled(&self, key: &PublicKey) -> bool {
        !self.is_admin(key) && self.rules().is_some_and(|rules| find(&rules.expelled, key).is_some())
    }

    pub fn is_muted(&self, key: &PublicKey) -> bool {
        !self.is_admin(key) && self.rules().is_some_and(|rules| find(&rules.muted, key).is_some())
    }

    pub fn expelled(&self) -> Vec<Listed> {
        self.rules().map(|rules| rules.expelled.clone()).unwrap_or_default()
    }

    pub fn admins(&self) -> Vec<Listed> {
        self.book.charter.as_ref().map(|charter| charter.value.admins.clone()).unwrap_or_default()
    }

    /// Los que hay, por nombre, sin contar el principal.
    pub fn subgroups(&self) -> Vec<(u32, String)> {
        let there = self.book.subgroups.iter().filter(|s| !s.value.gone);
        let mut there: Vec<_> = there.map(|s| (s.value.id, s.value.name.clone())).collect();
        there.sort_by_key(|(id, name)| (name.to_lowercase(), *id));
        there
    }

    /// `None` si ya no existe.
    pub fn subgroup(&self, id: u32) -> Option<String> {
        self.subgroups().into_iter().find(|(other, _)| *other == id).map(|(_, name)| name)
    }

    // --- Decidir. No hacen nada si a esta persona no le corresponde. ---

    /// Pasa a administrar un grupo que no tiene admin, como los creados antes de que existieran.
    pub fn claim(&mut self, name: &str) {
        if self.has_admin() {
            return;
        }
        let charter = Charter { since: now(), admins: Vec::new() };
        self.book.charter = Some(Signed::new(&self.key, &self.code, now(), charter));
        self.change_rules(|rules| rules.name = clean(name, MAX_NAME));
    }

    fn change_rules(&mut self, change: impl FnOnce(&mut Rules)) {
        if !self.i_am_admin() {
            return;
        }
        let (mut rules, at) = self.book.rules.as_ref().map_or_else(Default::default, |old| (old.value.clone(), old.at));
        change(&mut rules);
        self.book.rules = Some(Signed::new(&self.key, &self.code, now().max(at + 1), rules));
    }

    pub fn rename(&mut self, name: &str) {
        let name = clean(name, MAX_NAME);
        if !name.is_empty() {
            self.change_rules(|rules| rules.name = name);
        }
    }

    /// Si cualquiera puede crear subgrupos. Al cerrarlo, los que ya hay se quedan.
    pub fn set_open(&mut self, open: bool) {
        if !self.i_am_admin() {
            return;
        }
        let admins = self.book.clone();
        for old in &mut self.book.subgroups {
            if !open && !admins.is_admin(&old.by) {
                *old = Signed::new(&self.key, &self.code, now().max(old.at + 1), old.value.clone());
            }
        }
        self.change_rules(|rules| rules.open = open);
    }

    pub fn set_expelled(&mut self, key: PublicKey, name: &str, on: bool) {
        self.change_rules(|rules| list(&mut rules.expelled, key, name, on));
    }

    pub fn set_muted(&mut self, key: PublicKey, name: &str, on: bool) {
        self.change_rules(|rules| list(&mut rules.muted, key, name, on));
    }

    /// Solo quien fundó el grupo nombra a otros admins.
    pub fn set_admin(&mut self, key: PublicKey, name: &str, on: bool) {
        let Some(old) = self.book.charter.clone().filter(|old| old.by == self.me() && key != old.by) else { return };
        let mut charter = old.value;
        list(&mut charter.admins, key, name, on);
        self.book.charter = Some(Signed::new(&self.key, &self.code, now().max(old.at + 1), charter));
        // Lo que decidió quien deja de serlo sigue en pie, con otra firma.
        if let Some(rules) = self.book.rules.clone().filter(|rules| rules.by == key) {
            self.book.rules = Some(Signed::new(&self.key, &self.code, now().max(rules.at + 1), rules.value));
        }
        for old in self.book.subgroups.iter_mut().filter(|old| old.by == key) {
            *old = Signed::new(&self.key, &self.code, now().max(old.at + 1), old.value.clone());
        }
    }

    /// Devuelve el nuevo, o `None` si no se puede crear.
    pub fn create_subgroup(&mut self, name: &str) -> Option<u32> {
        let name = clean(name, MAX_NAME);
        if name.is_empty() || !self.can_create() || self.book.subgroups.len() >= MAX_RECORDS {
            return None;
        }
        let random = SecretKey::generate().to_bytes();
        let id = u32::from_le_bytes([random[0], random[1], random[2], random[3]]).max(1);
        let new = Subgroup { id, name, gone: false };
        self.book.subgroups.push(Signed::new(&self.key, &self.code, now(), new));
        Some(id)
    }

    pub fn rename_subgroup(&mut self, id: u32, name: &str) {
        let name = clean(name, MAX_NAME);
        if !name.is_empty() {
            self.change_subgroup(id, |subgroup| subgroup.name = name);
        }
    }

    pub fn remove_subgroup(&mut self, id: u32) {
        self.change_subgroup(id, |subgroup| subgroup.gone = true);
    }

    fn change_subgroup(&mut self, id: u32, change: impl FnOnce(&mut Subgroup)) {
        if !self.i_am_admin() {
            return;
        }
        if let Some(old) = self.book.subgroups.iter_mut().find(|old| old.value.id == id) {
            let mut value = old.value.clone();
            change(&mut value);
            *old = Signed::new(&self.key, &self.code, now().max(old.at + 1), value);
        }
    }

    /// Suma lo que sabe otro miembro. Devuelve si algo cambió.
    pub fn learn(&mut self, other: Book) -> bool {
        let before = self.book.clone();
        self.book.learn(other, &self.code);
        self.book != before
    }
}

impl Book {
    fn is_admin(&self, key: &PublicKey) -> bool {
        let Some(charter) = &self.charter else { return false };
        charter.by == *key || find(&charter.value.admins, key).is_some()
    }

    fn is_open(&self) -> bool {
        self.rules.as_ref().is_some_and(|rules| rules.value.open)
    }

    fn learn(&mut self, mut other: Self, code: &str) {
        if let Some(new) = other.charter.take()
            && self.charter.as_ref().is_none_or(|old| wins(&new, old, code))
            && new.value.admins.len() <= MAX_LISTED
            && new.is_valid(code)
        {
            self.charter = Some(new);
        }
        let rules = [self.rules.take(), other.rules.take()].into_iter().flatten().filter(|rules| {
            let fits = rules.value.expelled.len() <= MAX_LISTED && rules.value.muted.len() <= MAX_LISTED;
            fits && self.is_admin(&rules.by) && rules.is_valid(code)
        });
        self.rules = rules.max_by_key(|rules| (rules.at, rules.by));
        if let Some(rules) = &mut self.rules
            && rules.value.name.chars().count() > MAX_NAME
        {
            self.rules = None; // Ningún admin firma algo así desde la app.
        }

        for new in other.subgroups.into_iter().take(MAX_RECORDS) {
            let admin = self.is_admin(&new.by);
            let named = new.value.id != MAIN && new.value.name == clean(&new.value.name, MAX_NAME);
            if !named || !(admin || self.is_open()) {
                continue;
            }
            match self.subgroups.iter().position(|old| old.value.id == new.value.id) {
                Some(i) => {
                    let old = &self.subgroups[i];
                    let newer = (admin, new.at, new.by) > (self.is_admin(&old.by), old.at, old.by);
                    // Lo que creó una persona solo lo cambia ella o un admin.
                    if newer && (admin || new.by == old.by) && new.is_valid(code) {
                        self.subgroups[i] = new;
                    }
                }
                None => {
                    // Quien no es admin no pasa el tope, ni ocupa lugar con los que ya no existen.
                    let there = self.subgroups.iter().filter(|old| !old.value.gone).count();
                    let fits = admin || (!new.value.gone && there < MAX_SUBGROUPS);
                    if fits && self.subgroups.len() < MAX_RECORDS && new.is_valid(code) {
                        self.subgroups.push(new);
                    }
                }
            }
        }
        let (open, long_ago) = (self.is_open(), now().saturating_sub(REMEMBER_GONE));
        let mut subgroups = std::mem::take(&mut self.subgroups);
        subgroups.retain(|s| (open || self.is_admin(&s.by)) && !(s.value.gone && s.at < long_ago));
        subgroups.sort_by_key(|s| s.value.id);
        self.subgroups = subgroups;
    }
}

/// Entre dos que dicen administrar el mismo grupo. Si el código sale de la clave de uno, es ese.
// shortcut: en un grupo creado antes de la 0.9 el código no dice nada, y gana quien lo reclamó
// primero según su propio reloj: alguien con el código y otro programa podría mentir la fecha. Si
// llega a importar, hay que crear el grupo de nuevo, que ya nace con su admin.
fn wins(new: &Signed<Charter>, old: &Signed<Charter>, code: &str) -> bool {
    if new.by == old.by {
        return new.at > old.at;
    }
    let founder = |charter: &Signed<Charter>| code::of_founder(&charter.by) == code;
    (!founder(new), new.value.since, new.by) < (!founder(old), old.value.since, old.by)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(from: &Membership) -> Membership {
        let mut to = Membership::from(from.code.clone());
        to.learn(from.book());
        to
    }

    #[test]
    fn only_admins_decide_and_everyone_agrees() {
        let mut ana = Membership::found("Los de siempre", Scope::Gaming);
        let mut beto = copy(&ana);
        assert!(ana.i_am_admin() && ana.is_founder(&ana.me()) && !beto.i_am_admin());
        assert_eq!(beto.name(), Some("Los de siempre"));
        assert!(!beto.can_create() && beto.create_subgroup("Colado").is_none());
        beto.rename("Tomado");
        beto.claim("Tomado");
        assert_eq!(beto.name(), Some("Los de siempre"), "quien no es admin no decide");

        let dota = ana.create_subgroup("  Dota  ").unwrap();
        ana.create_subgroup("ajedrez").unwrap();
        assert!(beto.learn(ana.book()) && !beto.learn(ana.book()), "la segunda vez no trae nada");
        let names: Vec<_> = beto.subgroups().into_iter().map(|(_, name)| name).collect();
        assert_eq!(names, ["ajedrez", "Dota"]);
        assert_eq!(beto.room_code(dota), ana.room_code(dota), "se encuentran en el mismo");
        assert!(ana.room_code(dota) != ana.code && ana.room_code(MAIN) == ana.code);

        // Un admin nombrado decide; al dejar de serlo, lo que hizo queda y no puede hacer más.
        ana.set_admin(beto.me(), "Beto", true);
        beto.learn(ana.book());
        beto.remove_subgroup(dota);
        beto.set_expelled(ana.me(), "Ana", true);
        let expelled = SecretKey::generate().public();
        beto.set_expelled(expelled, "Dario", true);
        ana.learn(beto.book());
        assert!(ana.subgroup(dota).is_none() && ana.is_expelled(&expelled));
        assert!(!ana.is_expelled(&ana.me()), "a un admin no se lo saca");
        ana.set_admin(beto.me(), "Beto", false);
        beto.learn(ana.book());
        assert!(!beto.i_am_admin() && beto.is_expelled(&expelled) && beto.subgroup(dota).is_none());
        beto.set_admin(beto.me(), "Beto", true);
        assert!(!beto.i_am_admin(), "solo nombra quien fundó");
    }

    #[test]
    fn old_news_and_forgeries_change_nothing() {
        let mut ana = Membership::found("Grupo", Scope::Gaming);
        let id = ana.create_subgroup("Uno").unwrap();
        let old = ana.book();
        ana.rename_subgroup(id, "Dos");
        ana.rename("Otro nombre");
        let mut beto = copy(&ana);
        assert!(!beto.learn(old), "lo viejo no pisa lo nuevo");
        assert_eq!((beto.subgroup(id).unwrap().as_str(), beto.name()), ("Dos", Some("Otro nombre")));

        let mut touched = ana.book();
        touched.rules.as_mut().unwrap().value.name = "Falso".into();
        touched.rules.as_mut().unwrap().at += 10;
        touched.subgroups[0].value.name = "Falso".into();
        touched.subgroups[0].at += 10;
        assert!(!beto.learn(touched));
        // Firmado, pero en otro grupo.
        let mut other = Membership { code: code::generate(), ..ana.clone() };
        other.rename("De otro grupo");
        assert!(!beto.learn(other.book()));
        // Quien funda manda aunque otro diga que administra desde antes.
        let mut liar = Membership::from(ana.code.clone());
        liar.claim("Mío");
        let charter = Charter { since: 1, admins: Vec::new() };
        liar.book.charter = Some(Signed::new(&liar.key, &liar.code, 1, charter));
        assert!(!beto.learn(liar.book()));
        assert!(liar.learn(ana.book()) && liar.is_founder(&ana.me()), "y se entera de quién es");
    }

    #[test]
    fn a_group_from_before_can_get_an_admin() {
        let [mut ana, mut beto] = std::array::from_fn(|_| Membership::from("ABCDEFGHJK".to_owned()));
        assert!(!ana.has_admin() && ana.create_subgroup("Nada").is_none());
        ana.claim("Viejo");
        beto.claim("Viejo también");
        beto.book.charter = {
            let charter = Charter { since: now() + 5, admins: Vec::new() };
            Some(Signed::new(&beto.key, &beto.code, now(), charter))
        };
        let (a, b) = (ana.book(), beto.book());
        ana.learn(b);
        beto.learn(a);
        assert!(ana.i_am_admin() && !beto.i_am_admin(), "queda uno solo, el que lo pidió antes");
        assert_eq!(beto.name(), Some("Viejo"));
    }

    #[test]
    fn when_open_anyone_creates_but_only_admins_change_the_rest() {
        let mut ana = Membership::found("Grupo", Scope::Gaming);
        ana.set_open(true);
        let (mut beto, mut carla) = (copy(&ana), copy(&ana));
        let id = beto.create_subgroup("De Beto").unwrap();
        carla.learn(beto.book());
        assert_eq!(carla.subgroup(id).as_deref(), Some("De Beto"));
        carla.remove_subgroup(id);
        // Aunque su programa se lo permita.
        let gone = Subgroup { id, name: "De Beto".into(), gone: true };
        carla.book.subgroups[0] = Signed::new(&carla.key, &carla.code, now() + 9, gone);
        assert!(!ana.learn(carla.book()) || ana.subgroup(id).is_none(), "Ana todavía no lo conocía");
        let mut ana = Membership { key: ana.key.clone(), ..copy(&beto) };
        assert!(!ana.learn(carla.book()) && ana.subgroup(id).is_some());
        // Al cerrarlo, lo creado se queda y no se crea más.
        ana.set_open(false);
        beto.learn(ana.book());
        assert!(beto.subgroup(id).is_some() && beto.create_subgroup("Otro").is_none());
    }

    #[test]
    fn the_card_belongs_to_one_computer_in_one_group() {
        let [here, there] = std::array::from_fn(|_| SecretKey::generate().public());
        let (ana, other) = (Membership::found("Uno", Scope::Gaming), Membership::found("Dos", Scope::Gaming));
        let card = ana.card(here);
        assert!(ana.is_card_of(here, &card) && card.0 == ana.me());
        assert!(!ana.is_card_of(there, &card) && !other.is_card_of(here, &card));
    }

    #[test]
    fn only_the_founder_says_what_the_group_is_for() {
        let ana = Membership::found("Clase", Scope::Education);
        let mut beto = Membership::from(ana.code.clone());
        assert_eq!((beto.scope(), beto.capacity(MAIN)), (Scope::Gaming, 10));
        // Firmado por otro, o por ella para otro grupo.
        let forged = Signed::new(&beto.key, &beto.code, now(), Scope::Calls);
        let other = Signed::new(&ana.key, "0123456789", now(), Scope::Calls);
        for bad in [forged, other] {
            beto.learn_scope(Some(bad));
            assert_eq!(beto.scope(), Scope::Gaming);
        }
        beto.learn_scope(ana.signed_scope());
        assert_eq!((beto.scope(), beto.capacity(MAIN), beto.capacity(7)), (Scope::Education, 50, 10));
        // Sigue igual al guardarlo y al cambiar de código.
        let saved: Membership = serde_json::from_str(&serde_json::to_string(&beto).unwrap()).unwrap();
        assert_eq!(saved.scope(), Scope::Education);
        let new = ana.renewed().unwrap();
        assert_eq!(new.scope(), Scope::Education);
        assert_eq!(beto.moved_to(new.code.clone(), new.signed_scope()).scope(), Scope::Education);
        assert!(Membership::found("De siempre", Scope::Gaming).signed_scope().is_none(), "lo usan versiones viejas");
    }

    #[test]
    fn the_biggest_book_fits_in_a_message() {
        let mut ana = Membership::found(&"ñ".repeat(MAX_NAME), Scope::Gaming);
        let who = || SecretKey::generate().public();
        let long = "漢".repeat(MAX_NAME);
        (0..MAX_LISTED + 5).for_each(|_| {
            ana.set_admin(who(), &long, true);
            ana.set_expelled(who(), &long, true);
            ana.set_muted(who(), &long, true);
        });
        for _ in 0..MAX_RECORDS + 5 {
            if let Some(id) = ana.create_subgroup(&long) {
                ana.remove_subgroup(id);
            }
        }
        let size = postcard::to_stdvec(&ana.book()).unwrap().len();
        assert!(size < 60 * 1024, "{size}");
        assert_eq!(copy(&ana).book.subgroups.len(), MAX_RECORDS);
    }

    #[test]
    fn a_date_from_the_future_does_not_freeze_the_group() {
        let mut ana = Membership::found("Los de siempre", Scope::Gaming);
        let mut eva = copy(&ana);
        ana.set_admin(eva.me(), "Eva", true);
        eva.learn(ana.book());
        for at in [u64::MAX, u64::MAX - 1, now() + 2 * AHEAD] {
            let rules = Rules { name: "Tomado".into(), ..Default::default() };
            eva.book.rules = Some(Signed::new(&eva.key, &eva.code, at, rules));
            ana.learn(eva.book());
            assert_eq!(ana.name(), Some("Los de siempre"), "{at}");
        }
        // Con el reloj un poco adelantado sí vale, y después se puede cambiar.
        eva.book.rules = Some(Signed::new(&eva.key, &eva.code, now() + 60, Rules { name: "De Eva".into(), ..Default::default() }));
        ana.learn(eva.book());
        assert_eq!(ana.name(), Some("De Eva"));
        ana.rename("De Ana");
        assert!(eva.learn(ana.book()) && eva.name() == Some("De Ana"));
    }

    #[test]
    fn an_open_group_keeps_its_limit() {
        let mut ana = Membership::found("Los de siempre", Scope::Gaming);
        ana.set_open(true);
        let dota = ana.create_subgroup("Dota").unwrap();
        let mut eva = copy(&ana);
        let many = |eva: &Membership, gone| {
            let one = |id| Signed::new(&eva.key, &eva.code, 5, Subgroup { id, name: format!("s{id}"), gone });
            (1..=100).map(one).collect::<Vec<_>>()
        };
        eva.book.subgroups = many(&eva, true);
        ana.learn(eva.book());
        assert_eq!(ana.book.subgroups.len(), 1);
        eva.book.subgroups = many(&eva, false);
        ana.learn(eva.book());
        assert_eq!(ana.subgroups().len(), MAX_SUBGROUPS);
        assert!(ana.subgroup(dota).is_some());
    }

    #[test]
    fn a_new_code_keeps_the_people_and_settles_who_is_the_admin() {
        // Un grupo de antes de la 0.9: el código no dice de quién es.
        let mut ana = Membership::from(code::generate());
        ana.claim("Los de siempre");
        let (mut beto, eva) = (copy(&ana), copy(&ana));
        ana.set_admin(beto.me(), "Beto", true);
        ana.set_expelled(eva.me(), "Eva", true);
        let dota = ana.create_subgroup("Dota").unwrap();
        beto.learn(ana.book());
        assert!(beto.renewed().is_none(), "solo quien fundó el grupo");

        let mut new = ana.renewed().unwrap();
        assert!(new.code != ana.code && new.is_founder(&new.me()) && new.name() == Some("Los de siempre"));
        assert_eq!(new.subgroup(dota).as_deref(), Some("Dota"));
        let mut beto = beto.moved_to(new.code.clone(), None);
        beto.learn(new.book());
        assert!(beto.i_am_admin() && beto.is_expelled(&eva.me()));
        // Mentir la fecha ya no sirve.
        let mut eva = eva.moved_to(new.code.clone(), None);
        eva.book.charter = Some(Signed::new(&eva.key, &eva.code, 1, Charter { since: 0, admins: Vec::new() }));
        assert!(!new.learn(eva.book()) && new.i_am_admin());
    }
}
