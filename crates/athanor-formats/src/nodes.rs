//! Path nodes (`.ynd`): the traffic and pedestrian path graph of one 512 m map cell.
//!
//! The root (`NodeDictionary`) points at 40-byte nodes (vehicle nodes first, then pedestrian
//! ones) and 8-byte links; each node names its first link and how many it has.
//!
//! ```text
//! node: 0x10 u16 area  0x12 u16 id  0x14 u32 street  0x1A u16 first link
//!       0x1C i16 x/4   0x1E i16 y/4  0x20 u8 flags0  0x21 u8 flags1  0x22 i16 z/32
//!       0x24 u8 flags2  0x25 u8 link count << 3 | flags  0x26 u8 flags3  0x27 u8 flags4
//! link: 0x0 u16 area  0x2 u16 node  0x4 u8 flags0..2  0x7 u8 length
//! ```

use crate::res::Resource;

pub const YND_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathNode {
    pub area: u16,
    pub id: u16,
    pub street: u32,
    pub first_link: u16,
    pub link_count: u8,
    pub position: [f32; 3],
    /// flags0, flags1, flags2, the link count byte's low bits, flags3, flags4.
    pub flags: [u8; 6],
}

impl PathNode {
    /// The special type, flags1's top five bits: 2 parking, 10 ped crossing, 14 assisted
    /// movement, 15 traffic light stop, 16 stop sign, 17 caution, 18 ped crossing without wait,
    /// 19 emergency vehicles only, 20 off-road junction.
    pub fn special(&self) -> u8 {
        self.flags[1] >> 3
    }

    /// A pedestrian node rather than a vehicle one, as CodeWalker tells them apart.
    pub fn is_ped(&self) -> bool {
        matches!(self.special(), 10 | 14 | 18)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathLink {
    pub area: u16,
    pub node: u16,
    pub flags: [u8; 3],
    pub length: u8,
}

/// A junction: the height map of a road crossing, held by one node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Junction {
    /// The node's id in its area.
    pub node: u16,
    pub unknown: u16,
    pub max_z: i16,
    pub position: [i16; 2],
    pub min_z: i16,
    pub dim: [u8; 2],
    /// `dim[0] * dim[1]` heights.
    pub heightmap: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeDictionary {
    pub nodes: Vec<PathNode>,
    pub links: Vec<PathLink>,
    pub vehicle_nodes: u32,
    pub ped_nodes: u32,
    pub junctions: Vec<Junction>,
    /// The root's table word, kept for writing.
    pub vft: u32,
}

impl NodeDictionary {
    pub fn from_ynd(res: &Resource<'_>) -> Self {
        let r = res.root();
        let n = r.u32(0x18) as usize;
        let nl = r.u32(0x30) as usize;
        let mut d = Self {
            vehicle_nodes: r.u32(0x1C),
            ped_nodes: r.u32(0x20),
            vft: r.u32(0),
            ..Default::default()
        };
        if let Some(b) = r.deref(0x10) {
            d.nodes = (0..n)
                .map(|i| b.offset(i * 40))
                .map(|b| PathNode {
                    area: b.u16(0x10),
                    id: b.u16(0x12),
                    street: b.u32(0x14),
                    first_link: b.u16(0x1A),
                    link_count: b.u8(0x25) >> 3,
                    position: [
                        b.i16(0x1C) as f32 / 4.,
                        b.i16(0x1E) as f32 / 4.,
                        b.i16(0x22) as f32 / 32.,
                    ],
                    flags: [
                        b.u8(0x20),
                        b.u8(0x21),
                        b.u8(0x24),
                        b.u8(0x25) & 7,
                        b.u8(0x26),
                        b.u8(0x27),
                    ],
                })
                .collect();
        }
        if let Some(b) = r.deref(0x28) {
            d.links = (0..nl)
                .map(|i| b.offset(i * 8))
                .map(|b| PathLink {
                    area: b.u16(0),
                    node: b.u16(2),
                    flags: [b.u8(4), b.u8(5), b.u8(6)],
                    length: b.u8(7),
                })
                .collect();
        }
        // Junctions, through their references, as CodeWalker reads them.
        let (nj, nr, nh) = (r.u32(0x60) as usize, r.u16(0x5A) as usize, r.u32(0x64) as usize);
        let heights: Vec<u8> =
            r.deref(0x40).map_or_else(Vec::new, |b| (0..nh).map(|i| b.u8(i)).collect());
        if let (Some(jb), Some(rb)) = (r.deref(0x38), r.deref(0x50)) {
            for i in 0..nr {
                let rf = rb.offset(i * 8);
                let ji = rf.u16(4) as usize;
                if ji >= nj {
                    continue;
                }
                let j = jb.offset(ji * 12);
                let dim = [j.u8(10), j.u8(11)];
                let at = j.u16(8) as usize;
                let len = dim[0] as usize * dim[1] as usize;
                d.junctions.push(Junction {
                    node: rf.u16(2),
                    unknown: rf.u16(6),
                    max_z: j.i16(0),
                    position: [j.i16(2), j.i16(4)],
                    min_z: j.i16(6),
                    dim,
                    heightmap: heights
                        .get(at..at + len)
                        .map_or_else(|| vec![0; len], <[u8]>::to_vec),
                });
            }
        }
        d
    }

    /// The whole `.ynd` file: version 1, CodeWalker's layout of the root, then junction
    /// references, heights, junctions, links and nodes. Each node's first link is taken from
    /// where its links are in `links`, as stored.
    pub fn write_ynd(&self, area: u16) -> Vec<u8> {
        use crate::res_write::{PAGES_INFO, file_base, lay_out, rsc7};
        let heights: usize = self.junctions.iter().map(|j| j.heightmap.len()).sum();
        let lens = [
            0x70,
            PAGES_INFO,
            self.junctions.len() * 8,
            heights,
            self.junctions.len() * 12,
            self.links.len() * 8,
            self.nodes.len() * 40,
        ];
        let paged = lay_out(&lens);
        let mut d = paged.memory();
        // The source's table word; a new file has none, as CodeWalker writes one.
        file_base(&mut d, self.vft, &paged, 1);
        let ptr = |d: &mut [u8], at: usize, block: usize, n: usize| {
            let v = if n == 0 { 0 } else { paged.va(block) };
            d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        };
        let put = |d: &mut [u8], at: usize, b: &[u8]| d[at..at + b.len()].copy_from_slice(b);
        ptr(&mut d, 0x10, 6, self.nodes.len());
        put(&mut d, 0x18, &(self.nodes.len() as u32).to_le_bytes());
        put(&mut d, 0x1C, &self.vehicle_nodes.to_le_bytes());
        put(&mut d, 0x20, &self.ped_nodes.to_le_bytes());
        ptr(&mut d, 0x28, 5, self.links.len());
        put(&mut d, 0x30, &(self.links.len() as u32).to_le_bytes());
        ptr(&mut d, 0x38, 4, self.junctions.len());
        ptr(&mut d, 0x40, 3, heights);
        put(&mut d, 0x48, &1u32.to_le_bytes());
        ptr(&mut d, 0x50, 2, self.junctions.len());
        let nj = self.junctions.len() as u16;
        put(&mut d, 0x58, &nj.to_le_bytes());
        put(&mut d, 0x5A, &nj.to_le_bytes());
        put(&mut d, 0x60, &(self.junctions.len() as u32).to_le_bytes());
        put(&mut d, 0x64, &(heights as u32).to_le_bytes());

        let mut hat = 0usize;
        for (i, j) in self.junctions.iter().enumerate() {
            let r = paged.pos[2] + i * 8;
            put(&mut d, r, &area.to_le_bytes());
            put(&mut d, r + 2, &j.node.to_le_bytes());
            put(&mut d, r + 4, &(i as u16).to_le_bytes());
            put(&mut d, r + 6, &j.unknown.to_le_bytes());
            let b = paged.pos[4] + i * 12;
            put(&mut d, b, &j.max_z.to_le_bytes());
            put(&mut d, b + 2, &j.position[0].to_le_bytes());
            put(&mut d, b + 4, &j.position[1].to_le_bytes());
            put(&mut d, b + 6, &j.min_z.to_le_bytes());
            put(&mut d, b + 8, &(hat as u16).to_le_bytes());
            d[b + 10] = j.dim[0];
            d[b + 11] = j.dim[1];
            put(&mut d, paged.pos[3] + hat, &j.heightmap);
            hat += j.heightmap.len();
        }
        for (i, l) in self.links.iter().enumerate() {
            let b = paged.pos[5] + i * 8;
            put(&mut d, b, &l.area.to_le_bytes());
            put(&mut d, b + 2, &l.node.to_le_bytes());
            put(&mut d, b + 4, &l.flags);
            d[b + 7] = l.length;
        }
        let q = |v: f32, s: f32| ((v * s).round().clamp(-32768., 32767.) as i16).to_le_bytes();
        for (i, n) in self.nodes.iter().enumerate() {
            let b = paged.pos[6] + i * 40;
            put(&mut d, b + 0x10, &n.area.to_le_bytes());
            put(&mut d, b + 0x12, &n.id.to_le_bytes());
            put(&mut d, b + 0x14, &n.street.to_le_bytes());
            put(&mut d, b + 0x1A, &n.first_link.to_le_bytes());
            put(&mut d, b + 0x1C, &q(n.position[0], 4.));
            put(&mut d, b + 0x1E, &q(n.position[1], 4.));
            d[b + 0x20] = n.flags[0];
            d[b + 0x21] = n.flags[1];
            put(&mut d, b + 0x22, &q(n.position[2], 32.));
            d[b + 0x24] = n.flags[2];
            d[b + 0x25] = (n.link_count << 3) | (n.flags[3] & 7);
            d[b + 0x26] = n.flags[4];
            d[b + 0x27] = n.flags[5];
        }
        rsc7(&d, &paged, YND_VERSION)
    }

    /// The links leaving a node.
    pub fn links_of(&self, n: &PathNode) -> &[PathLink] {
        let s = (n.first_link as usize).min(self.links.len());
        let e = (s + n.link_count as usize).min(self.links.len());
        &self.links[s..e]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::res::test_util::resource;

    #[test]
    fn nodes_and_links() {
        let mut sys = vec![0u8; 0x70 + 2 * 40 + 8];
        let put = |s: &mut Vec<u8>, at: usize, b: &[u8]| s[at..at + b.len()].copy_from_slice(b);
        let nodes = 0x70usize;
        let links = nodes + 80;
        put(&mut sys, 0x10, &(0x5000_0000u64 + nodes as u64).to_le_bytes());
        put(&mut sys, 0x18, &2u32.to_le_bytes());
        put(&mut sys, 0x1C, &2u32.to_le_bytes());
        put(&mut sys, 0x28, &(0x5000_0000u64 + links as u64).to_le_bytes());
        put(&mut sys, 0x30, &1u32.to_le_bytes());
        // Node 0 at (100, -50, 12.5) with one link to node 1.
        put(&mut sys, nodes + 0x12, &0u16.to_le_bytes());
        put(&mut sys, nodes + 0x1C, &400i16.to_le_bytes());
        put(&mut sys, nodes + 0x1E, &(-200i16).to_le_bytes());
        put(&mut sys, nodes + 0x22, &400i16.to_le_bytes());
        put(&mut sys, nodes + 0x25, &[1 << 3]);
        // Node 1: a ped crossing (special 10).
        put(&mut sys, nodes + 40 + 0x12, &1u16.to_le_bytes());
        put(&mut sys, nodes + 40 + 0x21, &[10 << 3]);
        put(&mut sys, links + 2, &1u16.to_le_bytes());
        put(&mut sys, links + 7, &[12]);
        let res = resource(sys, Vec::new());
        let d = NodeDictionary::from_ynd(&res);
        assert_eq!(d.nodes.len(), 2);
        assert_eq!(d.nodes[0].position, [100., -50., 12.5]);
        let l = d.links_of(&d.nodes[0]);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].node, l[0].length), (1, 12));
        assert!(d.nodes[1].is_ped() && !d.nodes[0].is_ped());

        // Written and read back, with a junction on node 1.
        let mut e = d.clone();
        e.junctions.push(Junction {
            node: 1,
            max_z: 40,
            position: [8, -4],
            min_z: 2,
            dim: [2, 3],
            heightmap: vec![1, 2, 3, 4, 5, 6],
            ..Default::default()
        });
        let file = e.write_ynd(7);
        let res = Resource::from_file(&file).unwrap();
        let back = NodeDictionary::from_ynd(&res);
        assert_eq!(back, e);
    }
}
