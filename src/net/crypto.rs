//! Keys, pairing codes and the Noise handshakes.
use anyhow::{Result, anyhow, bail};
use blake2::{Blake2s256, Digest};
use snow::{Builder, HandshakeState};

/// Used once, to exchange long-term keys. Its security rests on the 80-bit one-time code.
const PAIR_PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
/// Used for every connection, same construction as WireGuard.
const LINK_PATTERN: &str = "Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"bridge/1";

pub type Key = [u8; 32];

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the operating system has no randomness source");
    b
}

pub fn generate_keypair() -> Result<(Key, Key)> {
    let kp = Builder::new(LINK_PATTERN.parse()?).generate_keypair()?;
    Ok((to_key(&kp.private)?, to_key(&kp.public)?))
}

pub fn to_key(b: &[u8]) -> Result<Key> {
    b.try_into().map_err(|_| anyhow!("key has the wrong length"))
}

/// No I, L, O or U, so a code cannot be misread.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LEN: usize = 16;

/// A fresh one-time code, 16 characters of 5 bits each: `K7QF-2M9X-...`.
pub fn new_code() -> String {
    let raw: [u8; CODE_LEN] = random();
    let mut s = String::new();
    for (i, b) in raw.iter().enumerate() {
        if i > 0 && i % 4 == 0 {
            s.push('-');
        }
        s.push(ALPHABET[(b & 31) as usize] as char);
    }
    s
}

/// Accepts lower case, spaces, missing dashes and the usual look-alikes.
pub fn code_to_psk(code: &str) -> Result<Key> {
    let mut clean = String::new();
    for c in code.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        let c = match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !c.is_ascii() || !ALPHABET.contains(&(c as u8)) {
            bail!("'{c}' is not used in pairing codes");
        }
        clean.push(c);
    }
    if clean.len() != CODE_LEN {
        bail!("a pairing code has {CODE_LEN} characters, this one has {}", clean.len());
    }
    let mut h = Blake2s256::new();
    h.update(b"bridge pairing code v1");
    h.update(clean.as_bytes());
    Ok(h.finalize().into())
}

pub fn pair_handshake(initiator: bool, psk: &Key) -> Result<HandshakeState> {
    let b = Builder::new(PAIR_PATTERN.parse()?).prologue(PROLOGUE)?.psk(0, psk)?;
    Ok(if initiator { b.build_initiator()? } else { b.build_responder()? })
}

/// For a file connection. `key` is random, used once, and known to the two laptops only.
pub fn line_handshake(initiator: bool, key: &Key) -> Result<HandshakeState> {
    let b = Builder::new(PAIR_PATTERN.parse()?).prologue(b"bridge/1 files")?.psk(0, key)?;
    Ok(if initiator { b.build_initiator()? } else { b.build_responder()? })
}

/// `peer` is required by the initiator; the responder learns it and must compare it.
pub fn link_handshake(initiator: bool, private: &Key, peer: &Key, psk: &Key) -> Result<HandshakeState> {
    let b = Builder::new(LINK_PATTERN.parse()?)
        .prologue(PROLOGUE)?
        .local_private_key(private)?
        .psk(2, psk)?;
    Ok(if initiator { b.remote_public_key(peer)?.build_initiator()? } else { b.build_responder()? })
}

/// Sliding window that rejects packets seen before (or too old to tell).
#[derive(Default)]
pub struct Replay {
    top: u64,
    seen: [u64; Self::WORDS],
}

impl Replay {
    const WORDS: usize = 32;
    const SPAN: u64 = (Self::WORDS as u64 - 1) * 64;

    /// Call only after the packet was authenticated. Counters start at 1.
    pub fn accept(&mut self, n: u64) -> bool {
        if n == 0 || n.saturating_add(Self::SPAN) <= self.top {
            return false;
        }
        if n > self.top {
            let (from, to) = (self.top / 64, n / 64);
            for w in (from + 1..=to).take(Self::WORDS) {
                // When jumping far ahead every word is stale, whichever ones we visit first.
                self.seen[(w % Self::WORDS as u64) as usize] = 0;
            }
            self.top = n;
        }
        let word = &mut self.seen[((n / 64) % Self::WORDS as u64) as usize];
        let bit = 1u64 << (n % 64);
        let fresh = *word & bit == 0;
        *word |= bit;
        fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_sloppy_typing() {
        let code = new_code();
        assert_eq!(code.len(), 19);
        let psk = code_to_psk(&code).unwrap();
        assert_eq!(psk, code_to_psk(&code.to_lowercase().replace('-', " ")).unwrap());
        assert_eq!(code_to_psk("OIL0-0000-0000-0000").unwrap(), code_to_psk("0110000000000000").unwrap());
        assert!(code_to_psk("ABC").is_err());
        assert!(code_to_psk("UUUU-0000-0000-0000").is_err());
        assert_ne!(new_code(), new_code());
    }

    #[test]
    fn replay_window() {
        let mut r = Replay::default();
        assert!(!r.accept(0));
        assert!(r.accept(1) && !r.accept(1));
        assert!(r.accept(100) && r.accept(50) && !r.accept(50) && !r.accept(100));
        assert!(r.accept(100_000));
        assert!(!r.accept(100), "too old");
        assert!(r.accept(99_999) && !r.accept(99_999));
        // Every counter is accepted exactly once, whatever the jumps.
        let mut r = Replay::default();
        let mut n = 1;
        for step in [1u64, 63, 64, 65, 500, 1983, 1984, 2048, 5000].iter().cycle().take(200) {
            n += step;
            assert!(r.accept(n), "{n}");
            assert!(!r.accept(n), "{n}");
        }
    }
}
