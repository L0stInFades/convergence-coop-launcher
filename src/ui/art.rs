//! Reads the animated title art out of the installed mod.
//!
//! The launcher ships none of that art itself; without it (or if a future
//! version stores it differently) the shaders paint a stand-in.

use std::{fs, path::Path};

use miniz_oxide::inflate::decompress_slice_iter_to_slice;

/// One texture holding every animation frame in a grid.
pub struct Atlas {
    data: Vec<u8>,
    start: usize,
    /// `DXGI_FORMAT`, always block-compressed with 16 bytes per 4x4 block.
    pub format: i32,
    pub width: u32,
    pub height: u32,
}

const FRAME: (u32, u32) = (1920, 1080);
const BC7_UNORM: u32 = 98;
const BC7_UNORM_SRGB: u32 = 99;

impl Atlas {
    pub fn load(root: &Path) -> Option<Self> {
        let packed = fs::read(root.join(r"mod\menu\hi\02_title.tpf.dcx")).ok()?;
        let data = unpack(&packed)?;
        let (start, width, height) = find(&data)?;
        Some(Self { data, start, format: BC7_UNORM as i32, width, height })
    }

    pub fn pixels(&self) -> &[u8] {
        &self.data[self.start..self.start + (self.width / 4 * 16 * (self.height / 4)) as usize]
    }

    pub fn row_bytes(&self) -> u32 {
        self.width / 4 * 16
    }

    pub fn grid(&self) -> (u32, u32) {
        (self.width / FRAME.0, self.height / FRAME.1)
    }
}

fn word(data: &[u8], at: usize) -> Option<[u8; 4]> {
    data.get(at..at + 4)?.try_into().ok()
}

fn le(data: &[u8], at: usize) -> Option<u32> {
    word(data, at).map(u32::from_le_bytes)
}

fn be(data: &[u8], at: usize) -> Option<u32> {
    word(data, at).map(u32::from_be_bytes)
}

/// Unwraps a DCX container that uses zlib ("DFLT").
fn unpack(dcx: &[u8]) -> Option<Vec<u8>> {
    let tags = [(0x00, b"DCX\0"), (0x18, b"DCS\0"), (0x28, b"DFLT"), (0x44, b"DCA\0")];
    if !tags.iter().all(|&(at, tag)| word(dcx, at) == Some(*tag)) {
        return None;
    }
    let (size, packed) = (be(dcx, 0x1C)? as usize, be(dcx, 0x20)? as usize);
    let start = 0x44 + be(dcx, 0x48)? as usize;
    // A size field gone wrong must not turn into a giant allocation.
    if size > 512 << 20 {
        return None;
    }
    let mut data = vec![0; size];
    let body = dcx.get(start..start.checked_add(packed)?)?;
    let written = decompress_slice_iter_to_slice(&mut data, [body].into_iter(), true, false).ok()?;
    (written == size).then_some(data)
}

/// Locates the largest texture of a TPF archive that is a grid of full frames.
/// Returns where its pixels start, and its size.
fn find(tpf: &[u8]) -> Option<(usize, u32, u32)> {
    if word(tpf, 0)? != *b"TPF\0" {
        return None;
    }
    (0..le(tpf, 8)? as usize)
        .filter_map(|index| {
            let entry = 16 + index * 20;
            let (start, size) = (le(tpf, entry)? as usize, le(tpf, entry + 4)? as usize);
            let (offset, width, height) = texture(tpf.get(start..start.checked_add(size)?)?)?;
            Some((start + offset, width, height))
        })
        .max_by_key(|&(_, width, height)| width as u64 * height as u64)
}

fn texture(dds: &[u8]) -> Option<(usize, u32, u32)> {
    const PIXELS: usize = 148;
    let format = le(dds, 128)?;
    if word(dds, 0)? != *b"DDS " || word(dds, 84)? != *b"DX10" {
        return None;
    }
    let (height, width) = (le(dds, 12)?, le(dds, 16)?);
    let whole = |size: u32, frame: u32| size >= frame && size.is_multiple_of(frame) && size <= 16384;
    let fits = whole(width, FRAME.0)
        && whole(height, FRAME.1)
        && dds.len() - PIXELS >= (width / 4 * 16 * (height / 4)) as usize;
    (fits && matches!(format, BC7_UNORM | BC7_UNORM_SRGB)).then_some((PIXELS, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::deflate::compress_to_vec_zlib;

    fn dds(width: u32, height: u32, format: u32) -> Vec<u8> {
        let mut dds = vec![0u8; 148 + (width / 4 * 16 * (height / 4)) as usize];
        dds[..4].copy_from_slice(b"DDS ");
        dds[12..16].copy_from_slice(&height.to_le_bytes());
        dds[16..20].copy_from_slice(&width.to_le_bytes());
        dds[84..88].copy_from_slice(b"DX10");
        dds[128..132].copy_from_slice(&format.to_le_bytes());
        dds
    }

    fn container(textures: &[Vec<u8>]) -> Vec<u8> {
        let mut tpf = b"TPF\0\0\0\0\0".to_vec();
        tpf.extend((textures.len() as u32).to_le_bytes());
        tpf.extend([0; 4]);
        let mut start = 16 + textures.len() * 20;
        for texture in textures {
            tpf.extend((start as u32).to_le_bytes());
            tpf.extend((texture.len() as u32).to_le_bytes());
            tpf.extend([0; 12]);
            start += texture.len();
        }
        textures.iter().for_each(|texture| tpf.extend(texture));

        let packed = compress_to_vec_zlib(&tpf, 1);
        let mut dcx = vec![0u8; 0x4C];
        for (at, tag) in [(0x00, b"DCX\0"), (0x18, b"DCS\0"), (0x28, b"DFLT"), (0x44, b"DCA\0")] {
            dcx[at..at + 4].copy_from_slice(tag);
        }
        dcx[0x1C..0x20].copy_from_slice(&(tpf.len() as u32).to_be_bytes());
        dcx[0x20..0x24].copy_from_slice(&(packed.len() as u32).to_be_bytes());
        dcx[0x48..0x4C].copy_from_slice(&8u32.to_be_bytes());
        dcx.extend(packed);
        dcx
    }

    #[test]
    fn picks_the_frame_grid_among_other_textures() {
        let file = container(&[dds(480, 120, 98), dds(3840, 2160, 98), dds(1920, 1080, 98)]);
        let data = unpack(&file).unwrap();
        let (_, width, height) = find(&data).unwrap();
        assert_eq!((width, height), (3840, 2160));
    }

    #[test]
    fn refuses_what_it_cannot_show() {
        let whole = container(&[dds(1920, 1080, 98)]);
        assert!(unpack(&whole[..whole.len() - 9]).is_none(), "truncated");
        assert!(unpack(b"DCX\0").is_none());
        let odd = unpack(&container(&[dds(1920, 1080, 71), dds(1000, 1000, 98)])).unwrap();
        assert!(find(&odd).is_none(), "other format, other shape");
    }
}
