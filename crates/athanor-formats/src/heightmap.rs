//! `heightmap.dat`: the coarse ground and roof heights the game keeps for the whole map, as
//! CodeWalker's `HeightmapFile` reads it. Big endian unless the magic reads `HMAP` little end
//! first; rows are compressed to their non-empty span.

/// A grid of quantized heights over a box: each cell's lowest and highest surface, 0 to 255
/// across the box's height.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Heightmap {
    pub width: usize,
    pub height: usize,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub max_heights: Vec<u8>,
    pub min_heights: Vec<u8>,
}

const MAGIC: u32 = 0x484D_4150;

impl Heightmap {
    pub fn parse(d: &[u8]) -> Option<Self> {
        let le = d.get(..4)? == MAGIC.to_le_bytes();
        let u16_at = |o: usize| -> Option<u16> {
            let b: [u8; 2] = d.get(o..o + 2)?.try_into().ok()?;
            Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
        };
        let u32_at = |o: usize| -> Option<u32> {
            let b: [u8; 4] = d.get(o..o + 4)?.try_into().ok()?;
            Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
        };
        let f32_at = |o: usize| u32_at(o).map(f32::from_bits);
        if !le && d.get(..4)? != MAGIC.to_be_bytes() {
            return None;
        }
        let compressed = u32_at(8)?;
        let (w, h) = (u16_at(12)? as usize, u16_at(14)? as usize);
        let v3 =
            |o: usize| -> Option<[f32; 3]> { Some([f32_at(o)?, f32_at(o + 4)?, f32_at(o + 8)?]) };
        let (min, max) = (v3(16)?, v3(28)?);
        let length = u32_at(40)? as usize;
        let mut at = 44;
        let n = w.checked_mul(h)?;
        if compressed == 0 {
            let cells = d.get(at..at + n.min(length))?.to_vec();
            return Some(Self {
                width: w,
                height: h,
                min,
                max,
                max_heights: cells.clone(),
                min_heights: cells,
            });
        }
        let mut rows = Vec::with_capacity(h);
        for _ in 0..h {
            rows.push((u16_at(at)? as usize, u16_at(at + 2)? as usize, u32_at(at + 4)? as i32));
            at += 8;
        }
        let dlen = length.checked_sub(h * 8)?;
        let data = d.get(at..at + dlen)?;
        let half = dlen / 2;
        let mut max_heights = vec![0; n];
        let mut min_heights = vec![0; n];
        for (y, &(start, count, offset)) in rows.iter().enumerate() {
            for x in start..(start + count).min(w) {
                let o = offset as isize + x as isize;
                if o < 0 {
                    continue;
                }
                let o = o as usize;
                max_heights[y * w + x] = data.get(o).copied().unwrap_or(0);
                min_heights[y * w + x] = data.get(o + half).copied().unwrap_or(0);
            }
        }
        Some(Self { width: w, height: h, min, max, max_heights, min_heights })
    }

    /// A cell's position at a quantized height.
    pub fn position(&self, x: usize, y: usize, q: u8) -> [f32; 3] {
        let s = |k: usize, n: f32| (self.max[k] - self.min[k]) / n.max(1.);
        [
            self.min[0] + s(0, (self.width - 1) as f32) * x as f32,
            self.min[1] + s(1, (self.height - 1) as f32) * y as f32,
            self.min[2] + s(2, 255.) * q as f32,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_compressed_rows() {
        // 2 x 1 grid, one row spanning both cells.
        let mut d = Vec::new();
        d.extend(MAGIC.to_be_bytes());
        d.extend([1, 1, 0, 0]);
        d.extend(1u32.to_be_bytes());
        d.extend(2u16.to_be_bytes());
        d.extend(1u16.to_be_bytes());
        for v in [0f32, 0., 0., 10., 10., 255.] {
            d.extend(v.to_be_bytes());
        }
        d.extend((8u32 + 4).to_be_bytes());
        d.extend(0u16.to_be_bytes());
        d.extend(2u16.to_be_bytes());
        d.extend(0i32.to_be_bytes());
        d.extend([200, 100, 20, 10]);
        let h = Heightmap::parse(&d).unwrap();
        assert_eq!(h.max_heights, [200, 100]);
        assert_eq!(h.min_heights, [20, 10]);
        assert_eq!(h.position(1, 0, 200), [10., 0., 200.]);
    }
}
