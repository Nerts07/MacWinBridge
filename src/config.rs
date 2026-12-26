//! Settings (`config.toml`, meant to be edited) and secrets (`identity.json`, not meant to be).
use crate::keymap::Shortcuts;
use crate::net::core::Peer;
use crate::net::crypto::{self, Key};
use crate::net::wire::Side;
use crate::platform;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::{env, fs};

pub const PORT: u16 = 47800;

/// `~/.bridge`, or `BRIDGE_HOME` to run a second, separate copy.
pub fn home() -> PathBuf {
    if let Some(h) = env::var_os("BRIDGE_HOME") {
        return h.into();
    }
    let base = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).expect("no home folder");
    Path::new(&base).join(".bridge")
}

/// `shortcuts`, the speeds and `corner` count on the laptop whose mouse and keyboard are used.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Where the Mac sits, seen from the Windows laptop. Both laptops keep the same value.
    pub side: Side,
    pub shortcuts: Shortcuts,
    pub mouse_speed: f64,
    pub scroll_speed: f64,
    /// Pixels at each end of the edge that never switch.
    pub corner: u32,
    pub audio: bool,
    pub volume: u8,
    pub max_audio_delay_ms: u32,
    pub mute_mac: bool,
    pub clipboard: bool,
    /// Copied files up to this total size are fetched as soon as you switch.
    pub fetch_ahead_mb: u32,
    pub port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            side: Side::Right,
            shortcuts: Shortcuts::default(),
            mouse_speed: 1.0,
            scroll_speed: 1.0,
            corner: 40,
            audio: true,
            volume: 100,
            max_audio_delay_ms: 150,
            mute_mac: true,
            clipboard: true,
            fetch_ahead_mb: 64,
            port: PORT,
        }
    }
}

impl Config {
    pub fn load(home: &Path) -> Result<Config> {
        let path = home.join("config.toml");
        match fs::read_to_string(&path) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("{} has a mistake", path.display())),
            Err(_) => Ok(Config::default()),
        }
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        write(&home.join("config.toml"), toml::to_string(self)?.as_bytes())
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Identity {
    private: String,
    public: String,
    peer: Option<SavedPeer>,
}

#[derive(Serialize, Deserialize, Clone)]
struct SavedPeer {
    name: String,
    public: String,
    psk: String,
    addr: Option<SocketAddr>,
    stamp: u64,
}

fn hex(k: &Key) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Result<Key> {
    let b: Vec<u8> = (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2).unwrap_or("x"), 16)).collect::<Result<_, _>>()?;
    crypto::to_key(&b)
}

impl Identity {
    pub fn load(home: &Path) -> Result<Identity> {
        let path = home.join("identity.json");
        if let Ok(sealed) = fs::read(&path) {
            let plain = platform::unseal(&sealed).with_context(|| format!("cannot read {}", path.display()))?;
            return serde_json::from_slice(&plain).context("identity.json is damaged; delete it and pair again");
        }
        let (private, public) = crypto::generate_keypair()?;
        let id = Identity { private: hex(&private), public: hex(&public), peer: None };
        id.save(home)?;
        Ok(id)
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        write(&home.join("identity.json"), &platform::seal(&serde_json::to_vec(self)?)?)
    }

    pub fn keys(&self) -> Result<(Key, Key)> {
        Ok((unhex(&self.private)?, unhex(&self.public)?))
    }

    pub fn peer(&self) -> Option<Peer> {
        let p = self.peer.as_ref()?;
        Some(Peer { public: unhex(&p.public).ok()?, psk: unhex(&p.psk).ok()? })
    }

    pub fn peer_name(&self) -> Option<String> {
        self.peer.as_ref().map(|p| p.name.clone())
    }

    pub fn set_peer(&mut self, peer: Option<(&Peer, String)>) {
        self.peer = peer.map(|(p, name)| SavedPeer { name, public: hex(&p.public), psk: hex(&p.psk), addr: None, stamp: 0 });
    }

    pub fn addr(&self) -> Option<SocketAddr> {
        self.peer.as_ref()?.addr
    }

    pub fn stamp(&self) -> u64 {
        self.peer.as_ref().map_or(0, |p| p.stamp)
    }

    pub fn set_seen(&mut self, addr: SocketAddr, stamp: u64) {
        if let Some(p) = &mut self.peer {
            p.addr = Some(addr);
            p.stamp = stamp;
        }
    }
}

/// Replaces the file in one step, so a crash cannot leave half of it. Readable by this user only.
fn write(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    platform::write_private(&tmp, data).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_secrets_survive_a_restart() {
        let dir = env::temp_dir().join(format!("bridge-test-{}", std::process::id()));
        platform::make_private_dir(&dir).unwrap();
        let c = Config { side: Side::Left, volume: 30, ..Config::default() };
        c.save(&dir).unwrap();
        assert_eq!(Config::load(&dir).unwrap().side, Side::Left);
        fs::write(dir.join("config.toml"), "side = \"top\"").unwrap();
        let c = Config::load(&dir).unwrap();
        assert_eq!((c.side, c.volume), (Side::Top, 100));
        fs::write(dir.join("config.toml"), "side = \"behind\"").unwrap();
        assert!(Config::load(&dir).is_err());

        let mut id = Identity::load(&dir).unwrap();
        let peer = Peer { public: [1; 32], psk: [0xAB; 32] };
        id.set_peer(Some((&peer, "Mac".into())));
        id.set_seen("10.0.0.2:47800".parse().unwrap(), 77);
        id.save(&dir).unwrap();
        let again = Identity::load(&dir).unwrap();
        assert_eq!(again.peer(), Some(peer));
        assert_eq!(again.keys().unwrap(), id.keys().unwrap());
        assert_eq!((again.stamp(), again.addr()), (77, id.addr()));
        let raw = fs::read(dir.join("identity.json")).unwrap();
        if cfg!(windows) {
            assert!(!raw.windows(8).any(|w| w == b"abababab"), "the secret must not be stored in the clear");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
