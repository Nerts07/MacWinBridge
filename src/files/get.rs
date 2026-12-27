//! Fetches files from the other laptop. An interrupted connection continues where it stopped.
use super::list::{Entry, free_path, safe_paths, to_time};
use super::send::{self, Ask};
use super::{Files, Job};
use crate::net::line::Line;
use crate::platform;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Listing {
    pub entries: Vec<Entry>,
    /// Names that are safe here, in the same order.
    pub paths: Vec<String>,
    pub skipped: Vec<String>,
}

impl Listing {
    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    /// The next file at or after `i`, leaving out folders.
    pub fn file_from(&self, i: u32) -> Option<u32> {
        (i..self.entries.len() as u32).find(|i| !self.entries[*i as usize].dir)
    }
}

/// Tries again for a moment, because the Wi-Fi may just have hiccuped.
pub fn fetch_list(files: &Files, offer: u64) -> Result<Listing> {
    let started = Instant::now();
    loop {
        match try_fetch_list(files, offer) {
            Err(e) if e.to_string() != GONE && started.elapsed() < Duration::from_secs(15) => {
                files.wait_until_up(Duration::from_secs(1));
                std::thread::sleep(Duration::from_millis(200));
            }
            r => return r,
        }
    }
}

fn try_fetch_list(files: &Files, offer: u64) -> Result<Listing> {
    let mut line = files.open_line()?;
    ask(&mut line, &Ask { offer, from: None })?;
    let (mut entries, mut skipped) = (vec![], vec![]);
    loop {
        let m = line.recv()?;
        match m.first() {
            Some(&send::LIST) => {
                let mut rest = &m[1..];
                while !rest.is_empty() {
                    let (e, tail) = postcard::take_from_bytes::<Entry>(rest)?;
                    entries.push(e);
                    rest = tail;
                }
            }
            Some(&send::SKIPPED) => skipped.push(String::from_utf8_lossy(&m[1..]).into_owned()),
            Some(&send::DONE) => break,
            Some(&send::GONE) => bail!(GONE),
            _ => bail!("unexpected answer"),
        }
    }
    let paths = safe_paths(&entries, cfg!(windows));
    Ok(Listing { entries, paths, skipped })
}

const GONE: &str = "these files are no longer offered; copy them again on the other laptop";

fn ask(line: &mut Line, a: &Ask) -> Result<()> {
    line.send(&postcard::to_stdvec(a)?)?;
    line.flush()
}

#[derive(Debug, PartialEq)]
pub enum Piece {
    /// More of the current file.
    Bytes(Vec<u8>),
    End(u32),
    Failed(u32, String),
    Done,
}

/// The contents of all files from a given one on, as one stream.
pub struct Download {
    files: Files,
    offer: u64,
    pub list: Arc<Listing>,
    at: u32,
    offset: u64,
    line: Option<Line>,
    /// How long to keep trying without any progress.
    patience: Duration,
    progress: Instant,
    job: Arc<Job>,
}

impl Download {
    pub fn new(files: Files, offer: u64, list: Arc<Listing>, at: u32, offset: u64, patience: Duration, job: Arc<Job>) -> Self {
        Download { files, offer, list, at, offset, line: None, patience, progress: Instant::now(), job }
    }

    pub fn next_piece(&mut self) -> Result<Piece> {
        loop {
            if self.job.is_cancelled() {
                bail!("stopped");
            }
            match self.attempt() {
                Ok(p) => {
                    self.progress = Instant::now();
                    return Ok(p);
                }
                Err(e) if e.to_string() == GONE => return Err(e),
                Err(e) => {
                    self.line = None;
                    if self.job.is_cancelled() {
                        bail!("stopped");
                    }
                    if self.progress.elapsed() > self.patience {
                        return Err(e.context("the connection was lost and did not come back"));
                    }
                    self.job.note_waiting();
                    self.files.wait_until_up(Duration::from_secs(1));
                    // Even if the laptops see each other, do not hammer.
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    fn attempt(&mut self) -> Result<Piece> {
        let Some(i) = self.list.file_from(self.at) else { return Ok(Piece::Done) };
        if self.line.is_none() {
            let mut l = self.files.open_line()?;
            self.job.attach(&l)?;
            ask(&mut l, &Ask { offer: self.offer, from: Some((i, self.offset)) })?;
            self.line = Some(l);
        }
        let m = self.line.as_mut().unwrap().recv()?;
        let number = || m.get(1..5).map(|b| u32::from_le_bytes(b.try_into().unwrap())).filter(|n| *n == i).context("files out of order");
        let size = self.list.entries[i as usize].size;
        let p = match m.first() {
            Some(&send::BYTES) => {
                self.offset += m.len() as u64 - 1;
                if self.offset > size {
                    bail!("more data than announced");
                }
                self.job.add(m.len() as u64 - 1);
                return Ok(Piece::Bytes(m[1..].to_vec()));
            }
            Some(&send::END) if self.offset == size => Piece::End(number()?),
            Some(&send::END) => bail!("less data than announced"),
            Some(&send::FAILED) => Piece::Failed(number()?, String::from_utf8_lossy(&m[5..]).into_owned()),
            Some(&send::GONE) => bail!(GONE),
            _ => bail!("unexpected answer"),
        };
        self.at = i + 1;
        self.offset = 0;
        Ok(p)
    }
}

/// A picture, into memory.
pub fn fetch_picture(files: &Files, offer: u64) -> Result<Vec<u8>> {
    const MAX: u64 = 300_000_000;
    let list = Arc::new(fetch_list(files, offer)?);
    if list.bytes() > MAX {
        bail!("it is too large");
    }
    let mut d = Download::new(files.clone(), offer, list, 0, 0, Duration::from_secs(20), Arc::default());
    let mut all = vec![];
    loop {
        match d.next_piece()? {
            Piece::Bytes(b) => all.extend(b),
            Piece::End(_) | Piece::Done => return Ok(all),
            Piece::Failed(_, why) => bail!(why),
        }
    }
}

/// Removes an unfinished file, whatever ends the copy.
struct Part(PathBuf, Option<File>);
impl Drop for Part {
    fn drop(&mut self) {
        self.1 = None;
        let _ = fs::remove_file(&self.0);
    }
}

/// Copies a whole selection into `folder`. Never replaces anything that is there already.
/// Returns the new top-level files and folders, and what had to be left out.
pub fn copy_into(files: &Files, offer: u64, folder: &Path, job: &Arc<Job>) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let list = Arc::new(fetch_list(files, offer)?);
    let total = list.bytes();
    job.set_total(total, list.entries.iter().filter(|e| !e.dir).count() as u32);
    if let Some(free) = platform::free_space(folder)
        && free < total.saturating_add(50_000_000)
    {
        bail!("not enough space in {}: {} needed, {} free", folder.display(), super::size(total), super::size(free));
    }
    // Only the outermost names can clash with what exists.
    let mut roots: HashMap<&str, PathBuf> = HashMap::new();
    let mut new = vec![];
    let mut places = vec![];
    for (p, e) in list.paths.iter().zip(&list.entries) {
        let (root, rest) = p.split_once('/').map_or((p.as_str(), None), |(a, b)| (a, Some(b)));
        let root = roots.entry(root).or_insert_with(|| {
            let mut to = free_path(folder, root);
            // Two selected things may have the same name when they come from different folders.
            let mut n = 2;
            while new.contains(&to) {
                to = free_path(folder, &format!("{root} ({n})"));
                n += 1;
            }
            new.push(to.clone());
            to
        });
        let place = rest.map_or(root.clone(), |r| r.split('/').fold(root.clone(), |a, n| a.join(n)));
        if e.dir {
            fs::create_dir_all(&place).with_context(|| format!("cannot create {}", place.display()))?;
        }
        places.push(place);
    }

    let mut left_out = list.skipped.clone();
    let mut d = Download::new(files.clone(), offer, list.clone(), 0, 0, Duration::from_secs(600), job.clone());
    let mut part: Option<Part> = None;
    let mut at = 0;
    let open = |i: u32| -> Result<Part> {
        let dir = places[i as usize].parent().unwrap_or(folder);
        fs::create_dir_all(dir)?;
        let p = dir.join(format!(".bridge-{offer:016x}-{i}.part"));
        let f = File::create(&p).with_context(|| format!("cannot write to {}", dir.display()))?;
        Ok(Part(p, Some(f)))
    };
    loop {
        match d.next_piece()? {
            Piece::Bytes(b) => {
                if part.is_none() {
                    let i = list.file_from(at).ok_or_else(|| anyhow!("more files than announced"))?;
                    job.set_name(&list.paths[i as usize]);
                    part = Some(open(i)?);
                }
                part.as_mut().unwrap().1.as_mut().unwrap().write_all(&b).context("cannot write the file")?;
            }
            Piece::End(i) => {
                // Empty files come without any bytes.
                let mut p = match part.take() {
                    Some(p) => p,
                    None => open(i)?,
                };
                if let Some(f) = p.1.take() {
                    let _ = f.set_modified(to_time(list.entries[i as usize].modified));
                }
                let mut to = places[i as usize].clone();
                if fs::symlink_metadata(&to).is_ok() {
                    // Something with this name appeared while we were copying.
                    to = free_path(to.parent().unwrap_or(folder), &to.file_name().unwrap_or_default().to_string_lossy());
                }
                fs::rename(&p.0, &to).with_context(|| format!("cannot create {}", to.display()))?;
                job.file_done();
                at = i + 1;
            }
            Piece::Failed(i, why) => {
                part = None;
                left_out.push(format!("{}: {why}", list.paths[i as usize]));
                at = i + 1;
            }
            Piece::Done => break,
        }
    }
    new.retain(|p| p.exists());
    Ok((new, left_out))
}
