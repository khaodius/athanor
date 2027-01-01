//! `waterheight.dat`: the rivers, lakes and pools the game knows the water height of, as
//! CodeWalker's `WatermapFile` reads it (big endian). The grid that indexes them is skipped;
//! only the items are kept.

/// A river (a chain of points, `w` unused), a lake (boxes: `xy` centre, `zw` half size) or a
/// pool (`position` and `size`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaterItem {
    pub kind: WaterKind,
    pub position: [f32; 3],
    pub size: [f32; 3],
    pub vectors: Vec<[f32; 4]>,
    /// `r | g << 8 | b << 16 | a << 24`.
    pub colour: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaterKind {
    #[default]
    River,
    Lake,
    Pool,
}

pub fn parse(d: &[u8]) -> Option<Vec<WaterItem>> {
    let u16_at = |o: usize| -> Option<usize> {
        Some(u16::from_be_bytes(d.get(o..o + 2)?.try_into().ok()?) as usize)
    };
    let u32_at =
        |o: usize| -> Option<u32> { Some(u32::from_be_bytes(d.get(o..o + 4)?.try_into().ok()?)) };
    let f32_at = |o: usize| u32_at(o).map(f32::from_bits);
    if d.get(..4)? != b"WMAP" {
        return None;
    }
    let height = u16_at(30)?;
    let inds = u32_at(32)? as usize;
    let refs = u32_at(36)? as usize;
    let (river_vecs, rivers) = (u16_at(40)?, u16_at(42)?);
    let (lake_vecs, lakes) = (u16_at(44)?, u16_at(46)?);
    let pools = u16_at(48)?;
    // Header (60 bytes with the 8 flag bytes), row headers, indices and references, then
    // padding to 16 bytes counted from the end of the header.
    let shorts = (inds + refs) * 2 + height * 4;
    let mut at = 60 + shorts + (16 - shorts % 16) % 16;
    let v4 = |o: usize| -> Option<[f32; 4]> {
        Some([f32_at(o)?, f32_at(o + 4)?, f32_at(o + 8)?, f32_at(o + 12)?])
    };
    let v3 = |o: usize| -> Option<[f32; 3]> { Some([f32_at(o)?, f32_at(o + 4)?, f32_at(o + 8)?]) };
    let mut out = Vec::with_capacity(rivers + lakes + pools);
    for (kind, nv, n) in
        [(WaterKind::River, river_vecs, rivers), (WaterKind::Lake, lake_vecs, lakes)]
    {
        let mut vecs = Vec::with_capacity(nv);
        for _ in 0..nv {
            vecs.push(v4(at)?);
            at += 16;
        }
        for _ in 0..n {
            let count = *d.get(at + 32)? as usize;
            let offset = u16_at(at + 34)?;
            out.push(WaterItem {
                kind,
                position: v3(at)?,
                size: v3(at + 16)?,
                vectors: vecs.get(offset..offset + count).map(<[_]>::to_vec).unwrap_or_default(),
                colour: 0,
            });
            at += 48;
        }
    }
    for _ in 0..pools {
        out.push(WaterItem {
            kind: WaterKind::Pool,
            position: v3(at)?,
            size: v3(at + 16)?,
            vectors: Vec::new(),
            colour: 0,
        });
        at += 32;
    }
    // One colour per item, packed ABGR.
    for item in &mut out {
        item.colour = u32_at(at).unwrap_or(0xFF80_0000);
        at += 4;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_items_after_the_grid() {
        let mut d = vec![0u8; 60];
        d[..4].copy_from_slice(b"WMAP");
        // height 1, 1 index, 1 reference: 8 bytes of shorts, padded to 16.
        d[30..32].copy_from_slice(&1u16.to_be_bytes());
        d[32..36].copy_from_slice(&1u32.to_be_bytes());
        d[36..40].copy_from_slice(&1u32.to_be_bytes());
        d[48..50].copy_from_slice(&1u16.to_be_bytes());
        d.extend([0u8; 16]);
        for v in [1f32, 2., 3., 0., 4., 5., 6., 0.] {
            d.extend(v.to_be_bytes());
        }
        d.extend(0x8000_00FFu32.to_be_bytes());
        let w = parse(&d).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].kind, WaterKind::Pool);
        assert_eq!(w[0].position, [1., 2., 3.]);
        assert_eq!(w[0].size, [4., 5., 6.]);
        assert_eq!(w[0].colour, 0x8000_00FF);
    }
}
