//! La pizarra de una clase: lo que dibuja un admin, y lo que cada uno guarda de eso para mostrarlo.
//! Son trazos y no video: pesan muy poco y se ven nítidos a cualquier tamaño.

use serde::{Deserialize, Serialize};

/// Dónde se dibuja.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Surface {
    /// En una hoja vacía.
    Blank,
    /// Encima de la pantalla que comparte.
    Screen,
}

/// En partes de la hoja: 0 es arriba a la izquierda, y 65535 abajo a la derecha.
pub type Point = (u16, u16);

/// Un trazo, o cómo sigue uno que ya empezó.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Piece {
    pub id: u32,
    /// Qué color y qué grosor de los que ofrece la app.
    pub ink: u8,
    pub wide: u8,
    pub points: Vec<Point>,
}

/// Con esto entra una pizarra muy llena, y a nadie le pesa guardarla ni dibujarla.
pub const MAX_STROKES: usize = 2000;
pub const MAX_POINTS: usize = 30_000;
/// Cuántos puntos van en un mensaje: cada uno ocupa hasta 6 bytes, y el tope es de 64 KB.
const PER_MESSAGE: usize = 6000;

#[derive(Clone, Debug)]
pub struct Board {
    pub surface: Surface,
    strokes: Vec<Piece>,
    points: usize,
}

impl Board {
    pub fn new(surface: Surface) -> Self {
        Self { surface, strokes: Vec::new(), points: 0 }
    }

    pub fn strokes(&self) -> &[Piece] {
        &self.strokes
    }

    /// Si `piece` entra completa.
    pub fn fits(&self, piece: &Piece) -> bool {
        self.points + piece.points.len() <= MAX_POINTS
            && (self.strokes.len() < MAX_STROKES || self.strokes.iter().any(|stroke| stroke.id == piece.id))
    }

    /// Lo que no entra se descarta, venga de donde venga. Devuelve si entró.
    pub fn add(&mut self, mut piece: Piece) -> bool {
        if piece.points.is_empty() || !self.fits(&piece) {
            return false;
        }
        // Casi siempre sigue el último.
        match self.strokes.iter().rposition(|stroke| stroke.id == piece.id) {
            Some(at) => {
                self.points += piece.points.len();
                self.strokes[at].points.append(&mut piece.points);
            }
            None => {
                self.points += piece.points.len();
                self.strokes.push(piece);
            }
        }
        true
    }

    pub fn erase(&mut self, ids: &[u32]) {
        self.strokes.retain(|stroke| !ids.contains(&stroke.id));
        self.points = self.strokes.iter().map(|stroke| stroke.points.len()).sum();
    }

    /// Todo lo dibujado, en mensajes que entran.
    pub fn messages(&self) -> Vec<Vec<Piece>> {
        pack(self.strokes.clone())
    }
}

/// Reparte en mensajes que entran en el tope.
pub fn pack(pieces: Vec<Piece>) -> Vec<Vec<Piece>> {
    let mut messages: Vec<Vec<Piece>> = Vec::new();
    let mut room = 0;
    for piece in pieces {
        for part in piece.points.chunks(PER_MESSAGE) {
            // Lo demás de un trazo ocupa menos que tres puntos.
            let size = part.len() + 3;
            if size > room {
                messages.push(Vec::new());
                room = PER_MESSAGE + 3;
            }
            room -= size;
            messages.last_mut().expect("se acaba de agregar").push(Piece { points: part.to_vec(), ..piece });
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(id: u32, points: usize) -> Piece {
        Piece { id, ink: 1, wide: 1, points: vec![(u16::MAX, u16::MAX); points] }
    }

    #[test]
    fn a_stroke_goes_on_and_is_erased_whole() {
        let mut board = Board::new(Surface::Blank);
        assert!(board.add(piece(1, 3)) && board.add(piece(2, 2)) && board.add(piece(1, 4)));
        assert_eq!(board.strokes().iter().map(|s| (s.id, s.points.len())).collect::<Vec<_>>(), [(1, 7), (2, 2)]);
        board.erase(&[1, 99]);
        assert_eq!((board.strokes().len(), board.points), (1, 2));
    }

    #[test]
    fn nobody_can_fill_the_memory() {
        let mut board = Board::new(Surface::Blank);
        assert!(!board.add(piece(1, MAX_POINTS + 5)) && board.add(piece(1, MAX_POINTS)));
        assert!(!board.add(piece(1, 1)) && !board.add(piece(2, 1)));
        assert_eq!((board.strokes().len(), board.points), (1, MAX_POINTS));
        board.erase(&[1]);
        (0..MAX_STROKES as u32 + 9).for_each(|id| _ = board.add(piece(id, 1)));
        assert_eq!(board.strokes().len(), MAX_STROKES);
    }

    #[test]
    fn a_full_board_travels_in_messages_that_fit() {
        for (strokes, each) in [(1, MAX_POINTS), (MAX_STROKES, MAX_POINTS / MAX_STROKES), (700, 41)] {
            let mut board = Board::new(Surface::Screen);
            (0..strokes as u32).for_each(|i| _ = board.add(piece(u32::MAX - i, each)));
            let mut copy = Board::new(Surface::Screen);
            for message in board.messages() {
                assert!(postcard::to_stdvec(&message).unwrap().len() < 60_000);
                message.into_iter().for_each(|piece| assert!(copy.add(piece)));
            }
            assert_eq!(copy.strokes(), board.strokes());
        }
    }
}
