//! Copied pictures. They travel as PNG, which the Mac speaks natively; Windows wants plain pixels too.
use anyhow::{Result, bail, ensure};
use std::io::Cursor;

/// Nothing sensible is larger, and a damaged header must not eat all memory.
const MAX_PIXELS: u64 = 100_000_000;

/// 8 bits each of red, green, blue and opacity, from the top left.
#[derive(Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// `rgb` without opacity: what is copied from a screen has none.
pub fn encode(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![];
    let mut e = png::Encoder::new(&mut out, width, height);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    // The network is quicker than strong compression.
    e.set_compression(png::Compression::Fast);
    e.write_header()?.write_image_data(rgb)?;
    Ok(out)
}

pub fn decode(data: &[u8]) -> Result<Picture> {
    let mut d = png::Decoder::new(Cursor::new(data));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info()?;
    let (width, height) = (r.info().width, r.info().height);
    ensure!(width as u64 * height as u64 <= MAX_PIXELS, "the picture is too large");
    let Some(size) = r.output_buffer_size() else { bail!("the picture is too large") };
    let mut buf = vec![0; size];
    let info = r.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => bail!("unexpected kind of PNG"),
    };
    Ok(Picture { width, height, rgba })
}

impl Picture {
    /// The oldest clipboard format there is, which every Windows program understands: 24 bits, from the
    /// bottom up. It knows no opacity, so what shines through becomes white.
    pub fn to_dib(&self) -> Vec<u8> {
        let row = (self.width as usize * 3).next_multiple_of(4);
        let mut d = Vec::with_capacity(40 + row * self.height as usize);
        d.extend(40u32.to_le_bytes());
        d.extend(self.width.to_le_bytes());
        d.extend(self.height.to_le_bytes());
        d.extend(1u16.to_le_bytes());
        d.extend(24u16.to_le_bytes());
        d.extend([0; 4]);
        d.extend(((row * self.height as usize) as u32).to_le_bytes());
        d.extend([0; 16]);
        for line in self.rgba.chunks_exact(self.width as usize * 4).rev() {
            let start = d.len();
            for p in line.chunks_exact(4) {
                let on_white = |c: u8| ((c as u32 * p[3] as u32 + 255 * (255 - p[3] as u32) + 127) / 255) as u8;
                d.extend([on_white(p[2]), on_white(p[1]), on_white(p[0])]);
            }
            d.resize(start + row, 0);
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_survive() {
        // 3 wide, so rows need padding.
        let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let p = decode(&encode(3, 2, &rgb).unwrap()).unwrap();
        assert_eq!((p.width, p.height), (3, 2));
        assert_eq!(p.rgba[..8], [255, 0, 0, 255, 0, 255, 0, 255]);
        let d = p.to_dib();
        assert_eq!(d.len(), 40 + 2 * 12);
        assert_eq!(d[40..52], [3, 2, 1, 6, 5, 4, 9, 8, 7, 0, 0, 0], "bottom row first, blue first");
        let half = Picture { width: 1, height: 1, rgba: vec![0, 0, 0, 0] };
        assert_eq!(half.to_dib()[40..43], [255, 255, 255]);
        assert!(decode(b"not a picture").is_err());
    }
}
