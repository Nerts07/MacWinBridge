//! The system clipboard. Test builds can swap it for a file (`BRIDGE_FAKE_CLIPBOARD`), so that tests
//! never touch the real one: the first line is a counter, the second `text`, `files` or `picture`, then the content
//! or its path.
#[cfg(windows)]
use crate::files::Files;
#[cfg(windows)]
use crate::net::wire::Offer;
use crate::platform;
use std::path::PathBuf;

#[cfg(feature = "sim")]
mod fake {
    use std::fs;
    use std::path::PathBuf;

    pub fn path() -> Option<PathBuf> {
        std::env::var_os("BRIDGE_FAKE_CLIPBOARD").map(Into::into)
    }

    pub fn read() -> (u64, String, String) {
        let s = fs::read_to_string(path().unwrap()).unwrap_or_default();
        let mut l = s.splitn(3, '\n');
        let mut next = || l.next().unwrap_or_default().to_string();
        (next().parse().unwrap_or(0), next(), next())
    }

    pub fn write(kind: &str, content: &str) -> u64 {
        let n = read().0 + 1;
        fs::write(path().unwrap(), format!("{n}\n{kind}\n{content}")).unwrap();
        n
    }
}

macro_rules! or_fake {
    ($fake:expr, $real:expr) => {{
        #[cfg(feature = "sim")]
        if fake::path().is_some() {
            return $fake;
        }
        $real
    }};
}

/// Goes up with every change, whoever makes it.
pub fn count() -> u64 {
    or_fake!(fake::read().0, platform::clipboard_count())
}

/// `None` if there is no text, or if it is marked as private.
pub fn text() -> Option<String> {
    or_fake!(Some(fake::read()).filter(|c| c.1 == "text").map(|c| c.2), platform::clipboard_text())
}

pub fn set_text(text: &str) -> u64 {
    or_fake!(fake::write("text", text), {
        platform::set_clipboard_text(text);
        platform::clipboard_count()
    })
}

/// A copied picture as PNG. `None` if there is none, or if it is marked as private.
pub fn picture() -> Option<Vec<u8>> {
    or_fake!(Some(fake::read()).filter(|c| c.1 == "picture").and_then(|c| std::fs::read(c.2).ok()), platform::clipboard_picture())
}

pub fn set_picture(png: &[u8]) -> u64 {
    or_fake!(
        {
            let p = fake::path().unwrap().with_extension("png");
            std::fs::write(&p, png).unwrap();
            fake::write("picture", &p.display().to_string())
        },
        {
            platform::set_clipboard_picture(png);
            platform::clipboard_count()
        }
    )
}

pub fn files() -> Option<Vec<PathBuf>> {
    or_fake!(Some(fake::read()).filter(|c| c.1 == "files").map(|c| c.2.lines().map(Into::into).collect()), platform::clipboard_files())
}

pub fn set_files(paths: &[PathBuf]) -> u64 {
    or_fake!(fake::write("files", &paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")), {
        platform::set_clipboard_files(paths);
        platform::clipboard_count()
    })
}

pub fn clear() -> u64 {
    or_fake!(fake::write("empty", ""), {
        platform::clear_clipboard();
        platform::clipboard_count()
    })
}

/// Puts files on the clipboard that are still on the other laptop. They travel when pasted.
#[cfg(windows)]
pub fn offer_files(files: &Files, offer: &Offer) -> Option<u64> {
    or_fake!(Some(fake::write("offer", &offer.name)), platform::remote_files::put_on_clipboard(files.clone(), offer.id))
}
