//! An encrypted TCP connection for files. TCP because the operating system moves bulk data with
//! far less CPU than we could, and because it keeps files out of the way of mouse and sound.
//!
//! Each line has its own random key, handed over through the encrypted main connection. The Mac
//! listens on a random port only for the moment it takes Windows to connect.
use super::crypto::{self, Key};
use anyhow::{Context, Result, bail};
use snow::TransportState;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Largest message, set by Noise.
const MAX_SEALED: usize = 65535;
pub const MAX_MESSAGE: usize = MAX_SEALED - 16;
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Line {
    sock: TcpStream,
    read: BufReader<TcpStream>,
    write: BufWriter<TcpStream>,
    noise: TransportState,
    sealed: Vec<u8>,
    plain: Vec<u8>,
    /// Dropped together with the line.
    pub guard: Option<Box<dyn std::any::Any + Send>>,
}

impl Drop for Line {
    fn drop(&mut self) {
        // Others hold copies of the socket, so it would stay open otherwise.
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

impl Line {
    pub fn connect(to: SocketAddr, key: &Key) -> Result<Line> {
        Line::start(TcpStream::connect_timeout(&to, PATIENCE)?, true, key)
    }

    /// Waits for the one expected caller. Anyone else is turned away.
    pub fn accept(l: TcpListener, from: IpAddr, key: &Key) -> Result<Line> {
        l.set_nonblocking(true)?;
        let t = Instant::now();
        while t.elapsed() < PATIENCE {
            match l.accept() {
                Ok((s, a)) if a.ip() == from => {
                    s.set_nonblocking(false)?;
                    // A stranger on the right address fails here; the real caller may still come.
                    if let Ok(line) = Line::start(s, false, key) {
                        return Ok(line);
                    }
                }
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(3)),
            }
        }
        bail!("the other laptop did not connect")
    }

    fn start(sock: TcpStream, initiator: bool, key: &Key) -> Result<Line> {
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(PATIENCE))?;
        let mut hs = crypto::line_handshake(initiator, key)?;
        let mut buf = [0u8; 256];
        let mut send = |hs: &mut snow::HandshakeState| -> Result<()> {
            let n = hs.write_message(&[], &mut buf[2..])?;
            buf[..2].copy_from_slice(&(n as u16).to_le_bytes());
            Ok((&sock).write_all(&buf[..n + 2])?)
        };
        let recv = |hs: &mut snow::HandshakeState| -> Result<()> {
            let mut len = [0u8; 2];
            (&sock).read_exact(&mut len)?;
            let mut m = vec![0u8; (u16::from_le_bytes(len) as usize).min(256)];
            (&sock).read_exact(&mut m)?;
            hs.read_message(&m, &mut [0u8; 256])?;
            Ok(())
        };
        if initiator {
            send(&mut hs)?;
            recv(&mut hs)?;
        } else {
            recv(&mut hs)?;
            send(&mut hs)?;
        }
        // From here on, the main connection notices when the other side is gone.
        sock.set_read_timeout(None)?;
        Ok(Line {
            read: BufReader::with_capacity(256 * 1024, sock.try_clone()?),
            write: BufWriter::with_capacity(256 * 1024, sock.try_clone()?),
            sock,
            noise: hs.into_transport_mode()?,
            sealed: vec![0; MAX_SEALED],
            plain: vec![0; MAX_SEALED],
            guard: None,
        })
    }

    /// To end the connection from another thread.
    pub fn handle(&self) -> Result<TcpStream> {
        Ok(self.sock.try_clone()?)
    }

    pub fn send(&mut self, plain: &[u8]) -> Result<()> {
        let n = self.noise.write_message(plain, &mut self.sealed)?;
        self.write.write_all(&(n as u16).to_le_bytes())?;
        self.write.write_all(&self.sealed[..n])?;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        Ok(self.write.flush()?)
    }

    pub fn recv(&mut self) -> Result<&[u8]> {
        let mut len = [0u8; 2];
        self.read.read_exact(&mut len).context("the connection was interrupted")?;
        let n = u16::from_le_bytes(len) as usize;
        self.read.read_exact(&mut self.sealed[..n]).context("the connection was interrupted")?;
        let n = self.noise.read_message(&self.sealed[..n], &mut self.plain)?;
        Ok(&self.plain[..n])
    }

    /// Waits until the other side has everything and hangs up.
    pub fn finish(mut self) {
        let _ = self.flush();
        let _ = self.sock.shutdown(std::net::Shutdown::Write);
        let _ = self.sock.set_read_timeout(Some(PATIENCE));
        let _ = std::io::copy(&mut self.read, &mut std::io::sink());
    }
}
