use hkdf::Hkdf;
use sha2::{Digest, Sha256};

/// Derives the session salt used for SAS and HKDF.
///
/// The two ephemeral public keys are sorted canonically before hashing so
/// both endpoints compute an identical salt without an extra exchange.
pub fn session_salt(pubkey_a: &[u8; 32], pubkey_b: &[u8; 32]) -> [u8; 16] {
    let digest = sha256_pair(pubkey_a, pubkey_b);
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&digest[..16]);
    salt
}

/// Derives the short authentication string shown on both screens during
/// pairing (RFC §8). Rendered as three two-digit groups, e.g. `42-71-19`.
pub fn derive_sas(pubkey_a: &[u8; 32], pubkey_b: &[u8; 32]) -> String {
    let salt = session_salt(pubkey_a, pubkey_b);
    let (first, second) = ordered(pubkey_a, pubkey_b);

    let mut hasher = Sha256::new();
    hasher.update(first);
    hasher.update(second);
    hasher.update(salt);
    let digest = hasher.finalize();

    let mut sas = String::with_capacity(8);
    for i in 0..3 {
        if i > 0 {
            sas.push('-');
        }
        sas.push_str(&format!("{:02}", digest[i] % 100));
    }
    sas
}

/// Derives the 32-byte session key from the X25519 shared secret (RFC §8).
pub fn derive_session_key(
    shared_secret: &[u8; 32],
    pubkey_a: &[u8; 32],
    pubkey_b: &[u8; 32],
) -> [u8; 32] {
    let salt = session_salt(pubkey_a, pubkey_b);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared_secret);
    let mut okm = [0u8; 32];
    hk.expand(b"parchbeam-session-key", &mut okm)
        .expect("32 bytes is a valid HKDF output length");
    okm
}

fn sha256_pair(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let (first, second) = ordered(a, b);
    let mut hasher = Sha256::new();
    hasher.update(first);
    hasher.update(second);
    hasher.finalize().into()
}

fn ordered<'a>(a: &'a [u8; 32], b: &'a [u8; 32]) -> (&'a [u8; 32], &'a [u8; 32]) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sas_is_symmetric_and_stable() {
        let a = [3u8; 32];
        let b = [5u8; 32];
        assert_eq!(derive_sas(&a, &b), derive_sas(&b, &a));
        let sas = derive_sas(&a, &b);
        let parts: Vec<&str> = sas.split('-').collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() == 2));
    }

    #[test]
    fn session_key_differs_across_peers() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        let c = [3u8; 32];
        let secret_ab = [9u8; 32];
        let secret_ac = [8u8; 32];
        let key_ab = derive_session_key(&secret_ab, &a, &b);
        let key_ac = derive_session_key(&secret_ac, &a, &c);
        assert_ne!(key_ab, key_ac);
        assert_eq!(key_ab, derive_session_key(&secret_ab, &b, &a));
    }

    #[test]
    fn salt_is_deterministic() {
        let a = [1u8; 32];
        let b = [2u8; 32];
        assert_eq!(session_salt(&a, &b), session_salt(&b, &a));
    }
}
