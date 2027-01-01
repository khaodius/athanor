//! Fragments (`.yft`): breakable and articulated objects, vehicles and some props.
//!
//! ```text
//! FragType (0x130)
//! 0x20 sphere centre, radius     0x30 main drawable (FragDrawable)
//! 0x38 extra drawables  0x40 their names  0x48 their count
//! 0x58 name                      0xA8 bone transforms
//! 0xD0 gravity factor  0xD4 buoyancy factor
//! 0xF0 physics LOD group         0xF8 cloth drawable
//! 0x110 light attributes list
//! ```
//!
//! A `FragDrawable` is a `DrawableBase` followed by a 4x4 matrix at 0xB0, a collision bound at
//! 0xF0 and a name at 0x130. Each physics child carries its own undamaged and damaged drawable,
//! placed by the LOD's fragment transforms.

use crate::drawable::Drawable;
use crate::res::{Block, Resource};

pub const YFT_VERSION: u32 = 162;

#[derive(Clone, Copy, Debug)]
pub struct Fragment<'r>(Block<'r>);

impl<'r> Fragment<'r> {
    pub fn from_yft(res: &'r Resource<'r>) -> Self {
        Self(res.root())
    }

    pub fn name(&self) -> &'r str {
        self.0.str(0x58).unwrap_or("")
    }

    pub fn sphere(&self) -> ([f32; 3], f32) {
        (self.0.vec3(0x20), self.0.f32(0x2C))
    }

    pub fn drawable(&self) -> Option<FragDrawable<'r>> {
        self.0.deref(0x30).map(FragDrawable)
    }

    /// Extra drawables with their names (vehicle variants, for instance).
    pub fn extra_drawables(&self) -> impl Iterator<Item = (&'r str, FragDrawable<'r>)> + use<'r> {
        let n = self.0.u32(0x48) as usize;
        let arr = self.0.deref(0x38);
        let names = self.0.deref(0x40);
        let res = self.0.resource();
        (0..if arr.is_some() { n } else { 0 }).filter_map(move |i| {
            let d = res.at(arr.unwrap().u64(i * 8))?;
            let name = names.and_then(|n| res.str_at(n.u64(i * 8))).unwrap_or("");
            Some((name, FragDrawable(d)))
        })
    }

    /// The default pose: one transform per bone, three rows each (`x' = row0.xyz · p + row0.w`),
    /// which CodeWalker places the drawable's models by.
    pub fn bone_pose(&self) -> Option<Vec<[[f32; 4]; 3]>> {
        let b = self.0.deref(0xA8)?;
        let n = b.u8(0x10) as usize;
        Some((0..n).map(|i| std::array::from_fn(|r| b.vec4(0x20 + i * 48 + r * 16))).collect())
    }

    pub fn cloth_drawable(&self) -> Option<FragDrawable<'r>> {
        self.0.deref(0xF8).map(FragDrawable)
    }

    pub fn gravity_factor(&self) -> f32 {
        self.0.f32(0xD0)
    }

    pub fn buoyancy_factor(&self) -> f32 {
        self.0.f32(0xD4)
    }

    /// Physics LOD 0, 1 or 2.
    pub fn physics_lod(&self, i: usize) -> Option<PhysicsLod<'r>> {
        self.0.deref(0xF0)?.deref(0x10 + i.min(2) * 8).map(PhysicsLod)
    }

    pub fn lights(&self) -> impl ExactSizeIterator<Item = Block<'r>> + use<'r> {
        self.0.struct_list(0x110, 0xA8)
    }

    pub fn block(&self) -> Block<'r> {
        self.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FragDrawable<'r>(Block<'r>);

impl<'r> FragDrawable<'r> {
    pub fn drawable(&self) -> Drawable<'r> {
        Drawable::base(self.0)
    }

    pub fn matrix(&self) -> [f32; 16] {
        std::array::from_fn(|k| self.0.f32(0xB0 + k * 4))
    }

    pub fn bound(&self) -> Option<Block<'r>> {
        self.0.deref(0xF0)
    }

    pub fn name(&self) -> &'r str {
        self.0.str(0x130).unwrap_or("")
    }
}

/// One physics LOD: groups of children, each child a breakable piece.
#[derive(Clone, Copy, Debug)]
pub struct PhysicsLod<'r>(Block<'r>);

impl<'r> PhysicsLod<'r> {
    pub fn child_count(&self) -> usize {
        self.0.u8(0x11D) as usize
    }

    pub fn group_count(&self) -> usize {
        self.0.u8(0x11A) as usize
    }

    pub fn children(&self) -> impl Iterator<Item = FragChild<'r>> + use<'r> {
        let n = self.child_count();
        let arr = self.0.deref(0xD0);
        let res = self.0.resource();
        (0..if arr.is_some() { n } else { 0 })
            .filter_map(move |i| res.at(arr.unwrap().u64(i * 8)).map(FragChild))
    }

    /// The offset added to every child's transform translation, as CodeWalker places child
    /// drawables (vehicle wheels and parts).
    pub fn position_offset(&self) -> [f32; 3] {
        self.0.vec3(0x30)
    }

    /// The composite collision bound of the whole LOD.
    pub fn bound(&self) -> Option<Block<'r>> {
        self.0.deref(0xE8)
    }

    /// Child `i`'s placement relative to the fragment root.
    pub fn transform(&self, i: usize) -> Option<[f32; 16]> {
        let t = self.0.deref(0x100)?;
        if i >= t.u32(0x10) as usize {
            return None;
        }
        let m = t.offset(0x20 + i * 64);
        Some(std::array::from_fn(|k| m.f32(k * 4)))
    }

    /// A group's name: the names block holds a pointer to each group's 40-byte name, inside
    /// the group itself (CodeWalker's `FragPhysGroupNamesBlock`).
    pub fn group_name(&self, i: usize) -> &'r str {
        if i >= self.group_count() {
            return "";
        }
        let Some(names) = self.0.deref(0xC0) else { return "" };
        let Some(name) = self.0.resource().at(names.u64(i * 8)) else { return "" };
        let s = name.slice(0, 40);
        let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        std::str::from_utf8(&s[..n]).unwrap_or("")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FragChild<'r>(Block<'r>);

impl<'r> FragChild<'r> {
    pub fn pristine_mass(&self) -> f32 {
        self.0.f32(0x08)
    }

    pub fn damaged_mass(&self) -> f32 {
        self.0.f32(0x0C)
    }

    pub fn group(&self) -> u16 {
        self.0.u16(0x10)
    }

    pub fn bone_tag(&self) -> u16 {
        self.0.u16(0x12)
    }

    pub fn drawable(&self) -> Option<FragDrawable<'r>> {
        self.0.deref(0xA0).map(FragDrawable)
    }

    pub fn damaged_drawable(&self) -> Option<FragDrawable<'r>> {
        self.0.deref(0xA8).map(FragDrawable)
    }
}
