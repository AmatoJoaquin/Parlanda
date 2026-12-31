//! Código de acceso y claves que se derivan de él.
//!
//! El código nunca viaja por la red: de él salen la identidad de la "puerta" de la sala
//! (a dónde llamar) y la clave con la que cada miembro demuestra que lo conoce.

use iroh::{EndpointId, PublicKey, SecretKey};

/// Base32 de Crockford: sin I, L, O ni U para que se pueda dictar sin confusiones.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 10; // 50 bits

pub fn generate() -> String {
    // SecretKey::generate usa el generador criptográfico del sistema.
    spell(SecretKey::generate().to_bytes())
}

fn spell(bytes: [u8; 32]) -> String {
    bytes[..LEN].iter().map(|b| ALPHABET[(b & 31) as usize] as char).collect()
}

/// El código de un grupo sale de la clave de quien lo crea: así, quien lo tiene puede comprobar
/// quién es su admin sin preguntarle a nadie.
pub fn of_founder(founder: &PublicKey) -> String {
    spell(blake3::derive_key("dslite v1 codigo de grupo", founder.as_bytes()))
}

/// El código con el que se encuentran los de un subgrupo. Lo calcula quien tiene el del grupo.
pub fn of_subgroup(group: &str, id: u32) -> String {
    spell(blake3::derive_key("dslite v1 subgrupo", &[group.as_bytes(), &id.to_le_bytes()].concat()))
}

/// Acepta minúsculas, espacios, guiones y las confusiones típicas (O→0, I/L→1).
pub fn normalize(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    let valid = code.len() == LEN && code.bytes().all(|b| ALPHABET.contains(&b));
    valid.then_some(code)
}

pub fn pretty(code: &str) -> String {
    format!("{}-{}", &code[..LEN / 2], &code[LEN / 2..])
}

#[derive(Clone)]
pub struct Keys {
    pub door: SecretKey,
    auth: [u8; 32],
}

impl Keys {
    /// Tarda unas decenas de ms a propósito: encarece adivinar códigos por fuerza bruta.
    pub fn derive(code: &str) -> Self {
        let mut seed = [0u8; 32];
        argon2::Argon2::default()
            .hash_password_into(code.as_bytes(), b"dslite sala v1", &mut seed)
            .expect("parámetros de argon2 constantes y válidos");
        Self {
            door: SecretKey::from_bytes(&blake3::derive_key("dslite v1 puerta", &seed)),
            auth: blake3::derive_key("dslite v1 acceso", &seed),
        }
    }

    /// Prueba de que `from` conoce el código. Va atada a los dos extremos, que QUIC ya
    /// autenticó, así que no sirve para reenviarla a otro.
    pub fn proof(&self, role: &str, from: EndpointId, to: EndpointId) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new_keyed(&self.auth);
        hasher.update(from.as_bytes()).update(to.as_bytes()).update(role.as_bytes());
        hasher.finalize().into()
    }

    pub fn verify(&self, proof: [u8; 32], role: &str, from: EndpointId, to: EndpointId) -> bool {
        // blake3::Hash compara en tiempo constante.
        blake3::Hash::from(self.proof(role, from, to)) == blake3::Hash::from(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_survives_how_people_type_it() {
        let code = generate();
        assert_eq!(normalize(&pretty(&code)), Some(code.clone()));
        assert_eq!(normalize(&format!("  {} ", pretty(&code).to_lowercase())), Some(code));
        assert_eq!(normalize("oil00-00000"), Some("0110000000".into()));
        for bad in ["", "ABC", "ABCDE-FGHJKM", "UUUUU-UUUUU", "ñandú-ñandú"] {
            assert_eq!(normalize(bad), None, "{bad}");
        }
    }

    #[test]
    fn proof_only_works_with_the_code_and_between_those_two() {
        let [a, b, c] = std::array::from_fn(|_| SecretKey::generate().public());
        let keys = Keys::derive("0123456789");
        let proof = keys.proof("malla", a, b);
        assert!(Keys::derive("0123456789").verify(proof, "malla", a, b));
        assert!(!Keys::derive("0123456780").verify(proof, "malla", a, b));
        assert!(!keys.verify(proof, "malla", a, c));
        assert!(!keys.verify(proof, "malla", b, a));
        assert!(!keys.verify(proof, "puerta", a, b));
    }
}
