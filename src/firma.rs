//! Sello al final del .exe: versión, firma y marca. Windows ignora lo que sobra al final de un
//! programa, así que sigue siendo un solo archivo y cualquiera puede pasárselo a otro.

use anyhow::{Context, Result, ensure};
use iroh::{PublicKey, SecretKey, Signature};

pub type Version = (u16, u16, u16);

const MARK: &[u8; 8] = b"DSLITE01";
const VERSION: usize = 6;
const TAIL: usize = VERSION + Signature::LENGTH + MARK.len();

#[allow(dead_code)] // La app solo comprueba; sella el programa `firmar`.
pub fn seal(mut exe: Vec<u8>, version: Version, key: &SecretKey) -> Vec<u8> {
    exe.extend(pack(version));
    let signature = key.sign(&exe);
    exe.extend(signature.to_bytes());
    exe.extend(MARK);
    exe
}

/// La versión de un programa, si está completo y lo firmó quien tiene la clave.
pub fn open(file: &[u8], key: &PublicKey) -> Result<Version> {
    ensure!(file.len() > TAIL && file.ends_with(MARK), "no tiene firma");
    let (signed, tail) = file.split_at(file.len() - TAIL + VERSION);
    let signature = tail.first_chunk().context("firma incompleta")?;
    key.verify(signed, &Signature::from_bytes(signature)).context("la firma no es válida")?;
    unpack(&signed[signed.len() - VERSION..]).context("versión incompleta")
}

pub fn pack((a, b, c): Version) -> [u8; VERSION] {
    let ([a, b], [c, d], [e, f]) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [a, b, c, d, e, f]
}

pub fn unpack(bytes: &[u8]) -> Option<Version> {
    let &[a, b, c, d, e, f] = bytes else { return None };
    Some((u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]), u16::from_le_bytes([e, f])))
}

/// La versión de este código, según Cargo.toml.
pub fn current() -> Version {
    let part = |text: &str| text.parse().expect("versión de Cargo.toml en números");
    (
        part(env!("CARGO_PKG_VERSION_MAJOR")),
        part(env!("CARGO_PKG_VERSION_MINOR")),
        part(env!("CARGO_PKG_VERSION_PATCH")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_untouched_file_of_the_publisher_opens() {
        let (key, other) = (SecretKey::from_bytes(&[1; 32]), SecretKey::from_bytes(&[2; 32]));
        let file = seal(b"MZ programa".to_vec(), (1, 20, 300), &key);
        assert_eq!(open(&file, &key.public()).unwrap(), (1, 20, 300));
        assert!(open(&file, &other.public()).is_err());
        for i in 0..file.len() {
            let mut touched = file.clone();
            touched[i] ^= 1;
            assert!(open(&touched, &key.public()).is_err(), "byte {i}");
        }
        for cut in [0, 1, TAIL, file.len() - 1] {
            assert!(open(&file[..cut], &key.public()).is_err(), "{cut} bytes");
        }
        assert!((0, 10, 0) > (0, 9, 9) && current() > (0, 0, 0));
    }
}
