//! What is in a copied selection, and which names are safe on the receiving side.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Entry {
    /// Relative, with `/` between folders. A folder comes before its contents.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: u64,
}

#[derive(Default, Debug)]
pub struct Walk {
    pub entries: Vec<(PathBuf, Entry)>,
    /// What could not be read, in words.
    pub skipped: Vec<String>,
}

pub fn modified(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

pub fn to_time(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

/// Lists everything below `roots`.
pub fn walk(roots: &[PathBuf]) -> Walk {
    let mut w = Walk::default();
    // Reversed, because the stack gives them back in the opposite order.
    let mut todo: Vec<(PathBuf, String)> = roots
        .iter()
        .rev()
        .map(|r| {
            let name = r.file_name().map(|n| n.to_string_lossy().into_owned());
            // A whole drive has no name of its own.
            (r.clone(), name.unwrap_or_else(|| r.display().to_string().chars().filter(|c| c.is_alphanumeric()).collect()))
        })
        .collect();
    while let Some((at, name)) = todo.pop() {
        let link = fs::symlink_metadata(&at).is_ok_and(|m| m.is_symlink());
        let m = match fs::metadata(&at) {
            Ok(m) => m,
            Err(e) => {
                w.skipped.push(format!("{name}: {}", plain(&e)));
                continue;
            }
        };
        if m.is_dir() {
            if link {
                // Could lead in circles, or to the whole disk.
                w.skipped.push(format!("{name}: a link to another folder"));
                continue;
            }
            match fs::read_dir(&at) {
                Ok(dir) => {
                    let mut names: Vec<_> = dir.flatten().map(|d| d.file_name()).filter(|n| n != ".DS_Store").collect();
                    names.sort();
                    todo.extend(names.into_iter().rev().map(|n| (at.join(&n), format!("{name}/{}", n.to_string_lossy()))));
                }
                Err(e) => w.skipped.push(format!("{name}: {}", plain(&e))),
            }
            w.entries.push((at, Entry { path: name, dir: true, size: 0, modified: modified(&m) }));
        } else if m.is_file() {
            w.entries.push((at, Entry { path: name, dir: false, size: m.len(), modified: modified(&m) }));
        } else {
            w.skipped.push(format!("{name}: not a normal file"));
        }
    }
    w
}

/// Adds up the size, but gives up when that takes noticeable time.
pub fn quick_size(roots: &[PathBuf]) -> Option<u64> {
    let t = Instant::now();
    let (mut todo, mut sum) = (roots.to_vec(), 0);
    while let Some(p) = todo.pop() {
        if t.elapsed() > Duration::from_millis(150) {
            return None;
        }
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            todo.extend(fs::read_dir(&p).ok()?.flatten().map(|d| d.path()));
        } else {
            sum += m.len();
        }
    }
    Some(sum)
}

pub fn plain(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "no permission to read it".into(),
        std::io::ErrorKind::NotFound => "it is gone".into(),
        _ => e.to_string(),
    }
}

/// Turns one name from the other laptop into one that is valid here and cannot point elsewhere.
fn safe_name(name: &str, windows: bool) -> String {
    // The Mac often stores "é" as "e" plus accent. Joined, it looks and sorts right everywhere.
    let mut s: String = name.nfc().map(|c| if c == '/' || c == '\0' || (windows && (c < ' ' || r#"<>:"\|?*"#.contains(c))) { '_' } else { c }).collect();
    if windows {
        let kept = s.trim_end_matches(['.', ' ']).len();
        let cut = s.len() - kept;
        s.truncate(kept);
        s.extend(std::iter::repeat_n('_', cut));
        let stem = s.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
        if device {
            s.insert(0, '_');
        }
    }
    if matches!(s.as_str(), "" | "." | "..") { "_".into() } else { s }
}

/// Safe names for a whole list. Two files never end up with the same one.
pub fn safe_paths(entries: &[Entry], windows: bool) -> Vec<String> {
    let mut used = HashSet::new();
    entries
        .iter()
        .map(|e| {
            let p = e.path.split('/').map(|n| safe_name(n, windows)).collect::<Vec<_>>().join("/");
            if e.dir {
                return p;
            }
            // Neither system tells upper and lower case apart by default.
            (1..).map(|n| numbered(&p, n)).find(|p| used.insert(p.to_lowercase())).unwrap()
        })
        .collect()
}

/// `photo.jpg`, `photo (2).jpg`, `photo (3).jpg`, ...
fn numbered(path: &str, n: u32) -> String {
    if n == 1 {
        return path.into();
    }
    let name = path.rfind('/').map_or(0, |i| i + 1);
    let dot = path[name..].rfind('.').filter(|i| *i > 0).map_or(path.len(), |i| name + i);
    format!("{} ({n}){}", &path[..dot], &path[dot..])
}

/// A path in `folder` that does not exist yet.
pub fn free_path(folder: &Path, name: &str) -> PathBuf {
    (1..).map(|n| folder.join(numbered(name, n))).find(|p| fs::symlink_metadata(p).is_err()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_the_other_side_are_made_safe() {
        for (bad, good) in [("..", "__"), ("", "_"), ("a:b?.txt", "a_b_.txt"), (r"..\..\evil", r".._.._evil"), ("C:", "C_"), ("trailing. ", "trailing__"), ("con.txt", "_con.txt"), ("COM1", "_COM1"), ("common", "common"), ("cafe\u{301}", "café"), ("нормально 🎉.txt", "нормально 🎉.txt")] {
            assert_eq!(safe_name(bad, true), good, "{bad:?}");
        }
        assert_eq!(safe_name("a:b?", false), "a:b?");
        assert_eq!(safe_name("..", false), "_");
        let e = |p: &str, dir| Entry { path: p.into(), dir, size: 0, modified: 0 };
        let list = [e("../../etc", true), e("../../etc/passwd", false), e("/abs", false), e("x/A.txt", false), e("x/a.txt", false), e("x/a?b", false), e("x/a*b", false)];
        assert_eq!(safe_paths(&list, true), ["__/__/etc", "__/__/etc/passwd", "_/abs", "x/A.txt", "x/a (2).txt", "x/a_b", "x/a_b (2)"]);
        assert_eq!(numbered("d.d/.hidden", 2), "d.d/.hidden (2)");
    }
}
