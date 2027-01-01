//! Textures copied out of their resources, ready to upload.

use athanor_formats::texture::Texture;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipLayout {
    pub width: u32,
    pub height: u32,
    /// Bytes per row of pixels, or of 4x4 blocks for block formats.
    pub row_pitch: u32,
    /// Rows of pixels or of blocks.
    pub rows: u32,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct TextureData {
    pub dxgi: u32,
    pub width: u32,
    pub height: u32,
    pub mips: Vec<MipLayout>,
    pub data: Vec<u8>,
}

impl TextureData {
    /// Copies a texture's pixels. `None` for formats the GPU path does not take, or for a
    /// texture without pixels. `max_size` drops the largest mips to fit a memory budget.
    pub fn from_texture(t: &Texture<'_>, max_size: u32) -> Option<Self> {
        let f = t.format();
        if f.dxgi() == 0 || !t.has_data() || t.depth() > 1 {
            return None;
        }
        let data = t.data();
        let mut mips: Vec<MipLayout> = Vec::new();
        let mut skip_bytes = 0usize;
        for m in t.mips() {
            if m.offset + m.len > data.len() {
                break;
            }
            if (m.width > max_size || m.height > max_size) && m.width > 4 && m.height > 4 {
                skip_bytes = m.offset + m.len;
                continue;
            }
            let rows = if f.block_bytes().is_some() { m.height.div_ceil(4) } else { m.height };
            mips.push(MipLayout {
                width: m.width,
                height: m.height,
                row_pitch: m.pitch as u32,
                rows,
                offset: m.offset - skip_bytes,
            });
        }
        let first = *mips.first()?;
        // Block formats need whole blocks at the top mip.
        if f.block_bytes().is_some() && (first.width % 4 != 0 || first.height % 4 != 0) {
            mips.truncate(1);
            if first.width < 4 || first.height < 4 {
                return None;
            }
        }
        let end = mips.last().map(|m| m.offset + (m.row_pitch * m.rows) as usize)?;
        let bytes = data.get(skip_bytes..skip_bytes + end)?.to_vec();
        let (w, h) = (mips[0].width, mips[0].height);
        Some(Self { dxgi: f.dxgi(), width: w, height: h, mips, data: bytes })
    }

    pub fn byte_size(&self) -> usize {
        self.data.len()
    }
}
