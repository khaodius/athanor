//! The game's map cache (`gta5_cache_y.dat`): text module headers each followed by a `u32`
//! byte length and packed records. Only the bounds store is read here: every static collision
//! file's name, box and layer.

/// One collision file's extent (`BoundsStoreItem`, 32 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundsItem {
    pub name: u32,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// 0 to 3: CodeWalker's collision layers.
    pub layer: u32,
}

fn f32_at(d: &[u8], at: usize) -> f32 {
    d.get(at..at + 4).map_or(0., |b| f32::from_le_bytes(b.try_into().unwrap()))
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// The bounds store of a cache file. Text starts after a 100-byte version field; a module's
/// records start right after its name's line feed.
pub fn bounds_store(data: &[u8]) -> Vec<BoundsItem> {
    let mut out = Vec::new();
    let mut i = 100;
    let mut line_start = i;
    while i < data.len() {
        match data[i] {
            0 => break,
            b'\n' => {
                let line = &data[line_start..i];
                let body = i + 1;
                if line == b"fwMapDataStore" || line == b"CInteriorProxy" || line == b"BoundsStore"
                {
                    let len = u32_at(data, body) as usize;
                    if line == b"BoundsStore" {
                        let recs = data.get(body + 4..body + 4 + len).unwrap_or(&[]);
                        for r in recs.as_chunks::<32>().0.iter() {
                            out.push(BoundsItem {
                                name: u32_at(r, 0),
                                min: [f32_at(r, 4), f32_at(r, 8), f32_at(r, 12)],
                                max: [f32_at(r, 16), f32_at(r, 20), f32_at(r, 24)],
                                // The layer is the low byte: the update's cache keeps 0x7F
                                // in the byte above it (0x7F00 to 0x7F02).
                                layer: u32_at(r, 28) & 0xFF,
                            });
                        }
                    }
                    i = body + 4 + len;
                    line_start = i;
                    continue;
                }
                line_start = body;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_bounds_store() {
        let mut d = vec![0u8; 100];
        d[..9].copy_from_slice(b"[VERSION]");
        d.extend_from_slice(b"<module>\nBoundsStore\n");
        d.extend_from_slice(&32u32.to_le_bytes());
        d.extend_from_slice(&7u32.to_le_bytes());
        for v in [1f32, 2., 3., 4., 5., 6.] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&2u32.to_le_bytes());
        d.extend_from_slice(b"\n</module>\n");
        let b = bounds_store(&d);
        assert_eq!(b, vec![BoundsItem { name: 7, min: [1., 2., 3.], max: [4., 5., 6.], layer: 2 }]);
    }

    #[test]
    fn layer_is_the_low_byte() {
        // update2.rpf's cache stores layers as 0x7F00, 0x7F01 and 0x7F02.
        let mut d = vec![0u8; 100];
        d.extend_from_slice(b"<module>\nBoundsStore\n");
        d.extend_from_slice(&64u32.to_le_bytes());
        for layer in [0x7F00u32, 0x7F02] {
            d.extend_from_slice(&9u32.to_le_bytes());
            d.extend_from_slice(&[0u8; 24]);
            d.extend_from_slice(&layer.to_le_bytes());
        }
        let layers: Vec<u32> = bounds_store(&d).iter().map(|b| b.layer).collect();
        assert_eq!(layers, [0, 2]);
    }
}
